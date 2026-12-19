use super::{
    CD_UNIT, DVD_UNIT, HEADER_SIZE, MediaError, MediaResult, ReadAt, decode_error, extent, field,
    vacant,
};
use chd::map::{CompressionTypeV5, Map, MapEntry};
use std::ops::Range;

const MAX_HUNK: u32 = 512 * 1024;
const MAX_EXPANDED_MAP: u64 = 32 * 1024 * 1024;
const MAX_COMPRESSED_MAP: u32 = 32 * 1024 * 1024;
const REFERENCE: u32 = 1 << 31;
const VISITING: u32 = 1 << 30;

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum Codec {
    Unused,
    Regular,
    CdSplit,
}

impl Codec {
    fn parse(tag: &[u8], unit: u32) -> MediaResult<Self> {
        match tag {
            [0, 0, 0, 0] => Ok(Self::Unused),
            b"zlib" | b"lzma" | b"huff" | b"flac" => Ok(Self::Regular),
            b"cdfl" if unit == CD_UNIT => Ok(Self::Regular),
            b"cdlz" | b"cdzl" if unit == CD_UNIT => Ok(Self::CdSplit),
            _ => Err(MediaError::Unsupported),
        }
    }
}

pub(super) struct Geometry {
    pub(super) unit: u32,
    pub(super) hunk: u32,
    pub(super) units: u32,
    hunks: u32,
    pub(super) codecs: [Codec; 4],
}

pub(super) struct Header {
    pub(super) raw: [u8; HEADER_SIZE],
    pub(super) geometry: Geometry,
    pub(super) map: Range<u64>,
    pub(super) map_header: Option<[u8; 16]>,
    pub(super) first_block: Option<u64>,
    pub(super) metadata: u64,
}

impl Header {
    pub(super) fn read(file: &mut impl ReadAt, len: u64) -> MediaResult<Self> {
        let mut raw = [0; HEADER_SIZE];
        extent(0, HEADER_SIZE as u64, len)?;
        file.read_exact_at(0, &mut raw)?;
        if &raw[..8] != b"MComprHD" {
            return Err(MediaError::Unrecognized);
        }
        if u32::from_be_bytes(field(&raw, 12)?) != 5 || raw[104..].iter().any(|&b| b != 0) {
            return Err(MediaError::Unsupported);
        }
        if u32::from_be_bytes(field(&raw, 8)?) != HEADER_SIZE as u32 {
            return Err(MediaError::Invalid);
        }
        let logical = u64::from_be_bytes(field(&raw, 32)?);
        let map_start = u64::from_be_bytes(field(&raw, 40)?);
        let metadata = u64::from_be_bytes(field(&raw, 48)?);
        let hunk = u32::from_be_bytes(field(&raw, 56)?);
        let unit = u32::from_be_bytes(field(&raw, 60)?);
        if !matches!(unit, CD_UNIT | DVD_UNIT) {
            return Err(MediaError::Unsupported);
        }
        if hunk > MAX_HUNK {
            return Err(MediaError::Limit);
        }
        if hunk == 0
            || logical == 0
            || !hunk.is_multiple_of(unit)
            || !logical.is_multiple_of(u64::from(unit))
        {
            return Err(MediaError::Invalid);
        }
        if map_start < HEADER_SIZE as u64 {
            return Err(MediaError::Invalid);
        }
        let units = u32::try_from(logical / u64::from(unit)).map_err(|_| MediaError::Limit)?;
        let hunks = units.div_ceil(hunk / unit);
        let mut codecs = [Codec::Unused; 4];
        let mut unused_slot = false;
        for (slot, tag) in codecs.iter_mut().zip(raw[16..32].as_chunks::<4>().0) {
            *slot = Codec::parse(tag, unit)?;
            if unused_slot && *slot != Codec::Unused {
                return Err(MediaError::Invalid);
            }
            unused_slot = *slot == Codec::Unused;
        }
        let compressed = codecs[0] != Codec::Unused;
        let expanded = u64::from(hunks) * if compressed { 12 } else { 4 };
        if expanded > MAX_EXPANDED_MAP {
            return Err(MediaError::Limit);
        }
        let (map_size, map_header, first_block) = if compressed {
            extent(map_start, 16, len)?;
            let mut prefix = [0; 16];
            file.read_exact_at(map_start, &mut prefix)?;
            let size = u32::from_be_bytes(field(&prefix, 0)?);
            if size > MAX_COMPRESSED_MAP {
                return Err(MediaError::Limit);
            }
            if size == 0 || prefix[12] > 24 || prefix[13] > 32 || prefix[14..] != [0, 0] {
                return Err(MediaError::Invalid);
            }
            let first = prefix[4..10]
                .iter()
                .fold(0u64, |n, &b| (n << 8) | u64::from(b));
            if first < HEADER_SIZE as u64 {
                return Err(MediaError::Invalid);
            }
            extent(first, 1, len)?;
            (16 + u64::from(size), Some(prefix), Some(first))
        } else {
            (expanded, None, None)
        };
        Ok(Self {
            raw,
            geometry: Geometry {
                unit,
                hunk,
                units,
                hunks,
                codecs,
            },
            map: extent(map_start, map_size, len)?,
            map_header,
            first_block,
            metadata,
        })
    }

    pub(super) fn validate_map(
        &self,
        map: &Map,
        file_len: u64,
        reserved: &[Range<u64>],
    ) -> MediaResult<(Vec<u32>, usize)> {
        let count = self.geometry.hunks;
        if map.len() != count as usize {
            return Err(MediaError::Invalid);
        }
        let mut roots = Vec::new();
        let mut scratch = 0;
        let mut next_block = self.first_block;
        for index in 0..count {
            let entry = map.get_entry(index as usize).ok_or(MediaError::Invalid)?;
            match Block::from_entry(entry)? {
                Block::Zero => {}
                Block::Reference(target) => {
                    if target >= u64::from(count) {
                        return Err(MediaError::Invalid);
                    }
                    if roots.is_empty() {
                        roots
                            .try_reserve_exact(count as usize)
                            .map_err(|_| MediaError::Limit)?;
                        roots.extend(0..count);
                    }
                    roots[index as usize] = REFERENCE | target as u32;
                }
                Block::Stored {
                    offset,
                    size,
                    codec,
                } => {
                    let hunk = self.geometry.hunk;
                    if let Some(i) = codec {
                        if self.geometry.codecs[i] == Codec::Unused || size == 0 || size > hunk {
                            return Err(MediaError::Invalid);
                        }
                        scratch = scratch.max(size as usize);
                    } else if size != hunk {
                        return Err(MediaError::Invalid);
                    }
                    let span = extent(offset, u64::from(size), file_len)?;
                    vacant(reserved, &span)?;
                    if let Some(next) = &mut next_block {
                        if *next != offset {
                            return Err(MediaError::Invalid);
                        }
                        *next = span.end;
                    }
                }
            }
        }
        resolve(&mut roots)?;
        Ok((roots, scratch))
    }
}

pub(super) enum Block {
    Zero,
    Reference(u64),
    Stored {
        offset: u64,
        size: u32,
        codec: Option<usize>,
    },
}

impl Block {
    pub(super) fn from_entry(entry: MapEntry<'_>) -> MediaResult<Self> {
        match entry {
            MapEntry::V5Uncompressed(e) => match e.block_offset().map_err(decode_error)? {
                0 => Ok(Self::Zero),
                offset => Ok(Self::Stored {
                    offset,
                    size: e.block_size(),
                    codec: None,
                }),
            },
            MapEntry::V5Compressed(e) => {
                use CompressionTypeV5 as C;
                let offset = e.block_offset().map_err(decode_error)?;
                let codec = match e.hunk_type().map_err(decode_error)? {
                    C::CompressionSelf => return Ok(Self::Reference(offset)),
                    C::CompressionParent => return Err(MediaError::Unsupported),
                    C::CompressionNone => None,
                    C::CompressionType0 => Some(0),
                    C::CompressionType1 => Some(1),
                    C::CompressionType2 => Some(2),
                    C::CompressionType3 => Some(3),
                    _ => return Err(MediaError::Invalid),
                };
                Ok(Self::Stored {
                    offset,
                    size: e.block_size().map_err(decode_error)?,
                    codec,
                })
            }
            MapEntry::LegacyEntry(_) => Err(MediaError::Unsupported),
        }
    }
}

fn resolve(roots: &mut [u32]) -> MediaResult<()> {
    for start in 0..roots.len() {
        let mut i = start;
        while roots[i] & REFERENCE != 0 {
            let link = roots[i];
            if link & VISITING != 0 {
                return Err(MediaError::Invalid);
            }
            roots[i] |= VISITING;
            i = (link & !REFERENCE) as usize;
        }
        let root = roots[i];
        let mut i = start;
        while roots[i] & VISITING != 0 {
            let next = (roots[i] & !(REFERENCE | VISITING)) as usize;
            roots[i] = root;
            i = next;
        }
    }
    Ok(())
}
