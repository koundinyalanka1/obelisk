use core::ops::Range;

use cpu_r3000a::Cpu;
use obelisk_media::{MediaError, ReadAt};

use crate::ps1::RAM_SIZE;

const HEADER_SIZE: usize = 0x800;
const READ_CHUNK: usize = 64 * 1024;
const DEFAULT_STACK: u32 = 0x801f_ff00;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LoadError {
    Media(MediaError),
    InvalidMagic,
    InvalidSize,
    UnsupportedHeader,
    InvalidAddress,
    EntryOutsidePayload,
    SectionOverlap,
    Allocation,
}

impl From<MediaError> for LoadError {
    fn from(error: MediaError) -> Self {
        Self::Media(error)
    }
}

pub(super) struct Executable {
    entry: u32,
    gp: u32,
    sp: u32,
    text: Range<usize>,
    bss: Range<usize>,
    payload: Vec<u8>,
}

fn word(header: &[u8; HEADER_SIZE], i: usize) -> u32 {
    u32::from_le_bytes([header[i], header[i + 1], header[i + 2], header[i + 3]])
}

fn word_offset(address: u32) -> Result<usize, LoadError> {
    let physical = address & 0x1fff_ffff;
    if !matches!(address & 0xe000_0000, 0 | 0x8000_0000 | 0xa000_0000)
        || physical >= RAM_SIZE as u32
        || !address.is_multiple_of(4)
    {
        return Err(LoadError::InvalidAddress);
    }
    Ok(physical as usize)
}

fn ram_span(address: u32, size: u32) -> Result<Range<usize>, LoadError> {
    let start = word_offset(address)?;
    if !size.is_multiple_of(4) {
        return Err(LoadError::InvalidAddress);
    }
    let end = start
        .checked_add(size as usize)
        .filter(|end| *end <= RAM_SIZE)
        .ok_or(LoadError::InvalidAddress)?;
    Ok(start..end)
}

fn stack_pointer(base: u32, offset: u32) -> Result<u32, LoadError> {
    if base == 0 {
        return (offset == 0)
            .then_some(DEFAULT_STACK)
            .ok_or(LoadError::InvalidAddress);
    }
    if ram_span(base, offset)?.end == RAM_SIZE {
        return Err(LoadError::InvalidAddress);
    }
    base.checked_add(offset).ok_or(LoadError::InvalidAddress)
}

impl Executable {
    pub(super) fn load(source: &mut impl ReadAt) -> Result<Self, LoadError> {
        let available = source
            .byte_len()
            .checked_sub(HEADER_SIZE as u64)
            .ok_or(MediaError::Truncated)?;
        if available > RAM_SIZE as u64 {
            return Err(LoadError::InvalidSize);
        }

        let mut header = [0; HEADER_SIZE];
        source.read_exact_at(0, &mut header)?;
        if &header[..8] != b"PS-X EXE" {
            return Err(LoadError::InvalidMagic);
        }
        if header[8..0x10] != [0; 8] || header[0x20..0x28] != [0; 8] {
            return Err(LoadError::UnsupportedHeader);
        }
        let size = word(&header, 0x1c);
        if size == 0 || size > RAM_SIZE as u32 || !size.is_multiple_of(HEADER_SIZE as u32) {
            return Err(LoadError::InvalidSize);
        }
        if available < u64::from(size) {
            return Err(MediaError::Truncated.into());
        }
        if available != u64::from(size) {
            return Err(LoadError::InvalidSize);
        }

        let text = ram_span(word(&header, 0x18), size)?;
        let entry = word(&header, 0x10);
        if !text.contains(&word_offset(entry)?) {
            return Err(LoadError::EntryOutsidePayload);
        }
        let bss = ram_span(word(&header, 0x28), word(&header, 0x2c))?;
        if !bss.is_empty() && bss.start < text.end && text.start < bss.end {
            return Err(LoadError::SectionOverlap);
        }
        let gp = word(&header, 0x14);
        word_offset(gp)?;
        let sp = stack_pointer(word(&header, 0x30), word(&header, 0x34))?;

        let mut payload = Vec::new();
        payload
            .try_reserve_exact(text.len())
            .map_err(|_| LoadError::Allocation)?;
        payload.resize(text.len(), 0);
        let mut offset = HEADER_SIZE as u64;
        for chunk in payload.chunks_mut(READ_CHUNK) {
            source.read_exact_at(offset, chunk)?;
            offset = offset
                .checked_add(chunk.len() as u64)
                .ok_or(LoadError::InvalidSize)?;
        }
        Ok(Self {
            entry,
            gp,
            sp,
            text,
            bss,
            payload,
        })
    }

    pub(super) fn identity(&self) -> [u8; 20] {
        let mut bytes = [0; 48];
        for (dst, word) in bytes[..28].as_chunks_mut::<4>().0.iter_mut().zip([
            self.entry,
            self.gp,
            self.sp,
            self.text.start as u32,
            self.text.end as u32,
            self.bss.start as u32,
            self.bss.end as u32,
        ]) {
            *dst = word.to_le_bytes();
        }
        bytes[28..].copy_from_slice(&emu_common::sha1(&self.payload));
        emu_common::sha1(&bytes)
    }

    pub(super) fn start(&self, ram: &mut [u8]) -> Cpu {
        ram[self.bss.clone()].fill(0);
        ram[self.text.clone()].copy_from_slice(&self.payload);
        let mut cpu = Cpu::new(self.entry);
        cpu.set_reg(28, self.gp);
        cpu.set_reg(29, self.sp);
        cpu.set_reg(30, self.sp);
        cpu
    }
}
