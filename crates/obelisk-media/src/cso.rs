//! Random access to version 1 CSO and ZSO containers. A small sliding
//! index window avoids allocating an entry for every sector of a DVD.
use super::{MediaError, MediaResult, ReadAt, SECTOR_SIZE};
use flate2::{Decompress, FlushDecompress, Status};

const HEADER: u64 = 24;
const STORED: u32 = 1 << 31;
const WINDOW: usize = 1024;

pub(super) struct Image<F> {
    file: F,
    bytes: u64,
    shift: u8,
    index_end: u64,
    index_at: Option<u64>,
    index: Box<[u8]>,
    packed: Vec<u8>,
    cached: Option<u64>,
    block: Vec<u8>,
    deflate: Option<Decompress>,
}

impl<F: ReadAt> Image<F> {
    pub(super) fn open(mut file: F) -> MediaResult<Self> {
        let mut header = [0; HEADER as usize];
        file.read_exact_at(0, &mut header)?;
        let deflate = match &header[..4] {
            b"CISO" => Some(Decompress::new(false)),
            b"ZISO" => None,
            _ => return Err(MediaError::Invalid),
        };
        let header_len = u32::from_le_bytes(header[4..8].try_into().unwrap());
        let bytes = u64::from_le_bytes(header[8..16].try_into().unwrap());
        let size = u32::from_le_bytes(header[16..20].try_into().unwrap());
        let shift = header[21];
        // Early writers left the header length at zero. v2 gives bit 31
        // a different meaning. Bound both workspace and alignment padding.
        if !matches!(header_len, 0 | 24) || header[20] > 1 || shift > 4 {
            return Err(MediaError::Unsupported);
        }
        if bytes == 0
            || !bytes.is_multiple_of(SECTOR_SIZE as u64)
            || !size.is_power_of_two()
            || !(2048..=65536).contains(&size)
        {
            return Err(MediaError::Invalid);
        }
        let index_end = HEADER + 4 * (bytes.div_ceil(u64::from(size)) + 1);
        if index_end > file.byte_len() {
            return Err(MediaError::Truncated);
        }
        Ok(Self {
            file,
            bytes,
            shift,
            index_end,
            index: vec![0; (WINDOW + 1) * 4].into_boxed_slice(),
            index_at: None,
            packed: vec![0; size as usize + (1 << shift)],
            cached: None,
            block: vec![0; size as usize],
            deflate,
        })
    }

    fn entry(&mut self, n: u64) -> MediaResult<(u64, usize, bool)> {
        let page = n / WINDOW as u64;
        if self.index_at != Some(page) {
            let pos = HEADER + page * (WINDOW as u64 * 4);
            let size = (self.index_end - pos).min(self.index.len() as u64) as usize;
            self.index_at = None;
            self.file.read_exact_at(pos, &mut self.index[..size])?;
            self.index_at = Some(page);
        }
        let first = n as usize % WINDOW * 4;
        let value = |i| u32::from_le_bytes(self.index[i..i + 4].try_into().unwrap());
        let offset = |v: u32| u64::from(v & !STORED) << self.shift;
        let start = offset(value(first));
        let end = offset(value(first + 4));
        if start < self.index_end || end <= start || end > self.file.byte_len() {
            return Err(MediaError::Invalid);
        }
        if end - start > self.packed.len() as u64 {
            return Err(MediaError::Limit);
        }
        Ok((start, (end - start) as usize, value(first) & STORED != 0))
    }

    fn load(&mut self, n: u64) -> MediaResult<()> {
        if self.cached == Some(n) {
            return Ok(());
        }
        let (offset, len, stored) = self.entry(n)?;
        let size = self.block.len() as u64;
        let valid = (self.bytes - n * size).min(size) as usize;
        self.cached = None;
        if stored {
            if len < valid {
                return Err(MediaError::Truncated);
            }
            self.file.read_exact_at(offset, &mut self.block[..valid])?;
        } else {
            let input = &mut self.packed[..len];
            self.file.read_exact_at(offset, input)?;
            let output = &mut self.block;
            if let Some(inflater) = &mut self.deflate {
                inflater.reset(false);
                let result = inflater.decompress(input, output, FlushDecompress::Finish);
                if !matches!(result, Ok(Status::StreamEnd)) || inflater.total_out() < valid as u64 {
                    return Err(MediaError::Invalid);
                }
            } else {
                // LZ4 blocks have no end marker. Adjacent index entries
                // include up to one alignment unit minus one of padding.
                let decoded = (0..len.min(1 << self.shift)).any(|padding| {
                    lz4_flex::block::decompress_into(&input[..len - padding], output)
                        .is_ok_and(|count| count == valid || count == output.len())
                });
                if !decoded {
                    return Err(MediaError::Invalid);
                }
            }
        }
        self.cached = Some(n);
        Ok(())
    }
}

impl<F: ReadAt> ReadAt for Image<F> {
    fn byte_len(&self) -> u64 {
        self.bytes
    }

    fn read_exact_at(&mut self, mut offset: u64, mut dst: &mut [u8]) -> MediaResult<()> {
        if offset > self.bytes || dst.len() as u64 > self.bytes - offset {
            return Err(MediaError::Truncated);
        }
        let size = self.block.len() as u64;
        while !dst.is_empty() {
            self.load(offset / size)?;
            let src = &self.block[(offset % size) as usize..];
            let count = src.len().min(dst.len());
            dst[..count].copy_from_slice(&src[..count]);
            offset += count as u64;
            dst = &mut dst[count..];
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{SectorReader, Source};
    use std::io::Write;

    #[derive(Clone)]
    struct Bytes(Vec<u8>);
    impl ReadAt for Bytes {
        fn byte_len(&self) -> u64 {
            self.0.len() as u64
        }
        fn read_exact_at(&mut self, at: u64, dst: &mut [u8]) -> MediaResult<()> {
            let src = self
                .0
                .get(at as usize..)
                .and_then(|data| data.get(..dst.len()))
                .ok_or(MediaError::Truncated)?;
            dst.copy_from_slice(src);
            Ok(())
        }
    }
    impl Source for Bytes {
        type File = Self;
        fn open(&self, _: &std::ffi::CStr) -> MediaResult<Self> {
            Ok(self.clone())
        }
    }

    fn encode(data: &[u8], zso: bool, size: usize, shift: u8) -> Bytes {
        let blocks = data.len().div_ceil(size);
        let mut image = vec![0; 24 + (blocks + 1) * 4];
        image[..4].copy_from_slice(if zso { b"ZISO" } else { b"CISO" });
        image[4] = 24;
        image[8..16].copy_from_slice(&(data.len() as u64).to_le_bytes());
        image[16..20].copy_from_slice(&(size as u32).to_le_bytes());
        image[20] = 1;
        image[21] = shift;
        for n in 0..=blocks {
            image.resize(image.len().next_multiple_of(1 << shift), 0);
            let stored = n % 3 == 1;
            let entry = (image.len() as u32 >> shift) | if stored { STORED } else { 0 };
            image[24 + 4 * n..28 + 4 * n].copy_from_slice(&entry.to_le_bytes());
            if n == blocks {
                break;
            }
            let src = &data[n * size..((n + 1) * size).min(data.len())];
            if stored {
                image.extend_from_slice(src);
            } else if zso {
                image.extend(lz4_flex::block::compress(src));
            } else {
                let mut writer =
                    flate2::write::DeflateEncoder::new(&mut image, flate2::Compression::fast());
                writer.write_all(src).unwrap();
                writer.finish().unwrap();
            }
        }
        Bytes(image)
    }

    #[test]
    fn compressed_discs_preserve_cooked_cd_and_dvd_layout() {
        let mut data = vec![0x32; SECTOR_SIZE * 35];
        data[16 * SECTOR_SIZE..][..7].copy_from_slice(b"\x01CD001\x01");
        for dvd in [false, true] {
            if dvd {
                data[20 * SECTOR_SIZE..][..6].copy_from_slice(b"\0NSR02");
            }
            for zso in [false, true] {
                let input = encode(&data, zso, 4096, 3);
                let mut disc = crate::open_disc(&input, c"disc").unwrap();
                assert_eq!(disc.sector_count(), 35);
                assert_eq!(disc.dvd(), dvd);
                let mut buf = [0; SECTOR_SIZE];
                for i in [34, 3, 16, 20, 2, 0, 34] {
                    disc.stream_user_sector(i, &mut buf).unwrap();
                    assert_eq!(
                        buf.as_slice(),
                        &data[i as usize * SECTOR_SIZE..][..SECTOR_SIZE]
                    );
                }
                assert!(disc.read_user_sector(35, &mut buf).is_err());
            }
        }
    }

    #[test]
    fn random_reads_cross_the_index_window_and_revisit_cached_data() {
        let mut data = vec![0; SECTOR_SIZE * (WINDOW + 3)];
        for (i, sector) in data.chunks_mut(SECTOR_SIZE).enumerate() {
            sector.fill(i as u8);
        }
        let mut image = Image::open(encode(&data, true, SECTOR_SIZE, 0)).unwrap();
        let mut dst = [0; SECTOR_SIZE + 1];
        for block in [WINDOW - 1, 1, WINDOW, 0] {
            let pos = block * SECTOR_SIZE + 100;
            image.read_exact_at(pos as u64, &mut dst).unwrap();
            assert_eq!(dst.as_slice(), &data[pos..pos + dst.len()]);
        }
        assert_eq!(
            image.read_exact_at(u64::MAX, &mut dst),
            Err(MediaError::Truncated)
        );
    }

    #[test]
    fn bad_extents_and_damaged_blocks_cannot_reuse_the_previous_output() {
        for zso in [false, true] {
            let mut file = encode(&[5; SECTOR_SIZE * 4], zso, SECTOR_SIZE, 0);
            let offset = u32::from_le_bytes(file.0[32..36].try_into().unwrap()) as usize;
            file.0[offset..].fill(0);
            let mut image = Image::open(file.clone()).unwrap();
            let mut dst = [0; SECTOR_SIZE];
            image.read_exact_at(0, &mut dst).unwrap();
            assert!(image.read_exact_at(4096, &mut dst).is_err());
            assert!(image.read_exact_at(4096, &mut dst).is_err());
            file.0[24..28].fill(0);
            let mut image = Image::open(file.clone()).unwrap();
            assert_eq!(image.read_exact_at(0, &mut dst), Err(MediaError::Invalid));
            file.0[21] = 63;
            assert!(Image::open(file).is_err());
        }
    }
}
