use crate::{Console, DiscPolicy, MediaError, MediaResult, Region, Sector, SectorReader};

#[cfg(test)]
mod tests;

const BLOCK: usize = 2048;
const FIRST_DESCRIPTOR: u32 = 16;
const MAX_DESCRIPTORS: u32 = 32;
const MAX_DIR_BLOCKS: u32 = 128;
const MAX_CONFIG: usize = 8192;
const MAX_PATH: usize = 255;
const MAX_COMPONENTS: usize = 8;
const MAX_PROGRAM_HEADERS: u16 = 64;

fn le16(data: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([data[at], data[at + 1]])
}

fn le32(data: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]])
}

fn both16(data: &[u8], at: usize) -> MediaResult<u16> {
    let value = le16(data, at);
    if data[at + 2..at + 4] != value.to_be_bytes() {
        return Err(MediaError::Invalid);
    }
    Ok(value)
}

fn both32(data: &[u8], at: usize) -> MediaResult<u32> {
    let value = le32(data, at);
    if data[at + 4..at + 8] != value.to_be_bytes() {
        return Err(MediaError::Invalid);
    }
    Ok(value)
}

#[derive(Clone, Copy)]
struct Extent {
    lba: u32,
    bytes: u32,
}

impl Extent {
    fn blocks(self) -> u32 {
        self.bytes.div_ceil(BLOCK as u32)
    }

    fn within(self, blocks: u32) -> bool {
        self.lba <= blocks && self.blocks() <= blocks - self.lba
    }

    fn check_range(self, offset: u32, len: u32) -> MediaResult<()> {
        if offset > self.bytes || len > self.bytes - offset {
            return Err(MediaError::Truncated);
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
struct Entry {
    extent: Extent,
    directory: bool,
}

impl Entry {
    fn file(self) -> MediaResult<Extent> {
        if self.directory {
            return Err(MediaError::Invalid);
        }
        Ok(self.extent)
    }
}

fn record_name(data: &[u8]) -> MediaResult<&[u8]> {
    if data.len() < 34 || data.len() != usize::from(data[0]) || !data.len().is_multiple_of(2) {
        return Err(MediaError::Invalid);
    }
    let name_len = usize::from(data[32]);
    let end = 33 + name_len;
    if name_len == 0
        || end > data.len()
        || (name_len.is_multiple_of(2) && data.get(end) != Some(&0))
    {
        return Err(MediaError::Invalid);
    }
    Ok(&data[33..end])
}

// Only interpret extent metadata for entries on the boot path. Some mastered
// discs set nonstandard flags on unrelated asset directories.
fn entry(data: &[u8], name: &[u8], volume_blocks: u32) -> MediaResult<Entry> {
    let flags = data[25];
    if flags & 0x60 != 0 || flags & 6 == 6 {
        return Err(MediaError::Invalid);
    }
    // Hidden and associated-file attributes leave contiguous file extents intact.
    // find() still rejects two matching entries rather than choosing an extent.
    if flags & !0x07 != 0 || data[26] != 0 || data[27] != 0 || both16(data, 28)? != 1 {
        return Err(MediaError::Unsupported);
    }
    let directory = flags & 2 != 0;
    let extent = Extent {
        lba: both32(data, 2)?
            .checked_add(u32::from(data[1]))
            .ok_or(MediaError::Invalid)?,
        bytes: both32(data, 10)?,
    };
    if !extent.within(volume_blocks)
        || (directory && extent.bytes == 0)
        || (!directory && matches!(name, [0] | [1]))
    {
        return Err(MediaError::Invalid);
    }
    Ok(Entry { extent, directory })
}

#[derive(Clone, Copy)]
struct Volume {
    blocks: u32,
    root: Extent,
}

impl Volume {
    fn primary(data: &Sector) -> MediaResult<Self> {
        let blocks = both32(data, 80)?;
        if both16(data, 120)? != 1
            || both16(data, 124)? != 1
            || both16(data, 128)? != BLOCK as u16
            || data[881] != 1
        {
            return Err(MediaError::Unsupported);
        }
        let bytes = both32(data, 132)?;
        for (lba, required) in [
            (le32(data, 140), true),
            (le32(data, 144), false),
            (le32(data, 148).swap_bytes(), true),
            (le32(data, 152).swap_bytes(), false),
        ] {
            if lba == 0 {
                if required && bytes != 0 {
                    return Err(MediaError::Invalid);
                }
            } else if bytes == 0 || !(Extent { lba, bytes }).within(blocks) {
                return Err(MediaError::Invalid);
            }
        }
        let root_record = &data[156..190];
        let name = record_name(root_record)?;
        let root = entry(root_record, name, blocks)?;
        if !matches!(name, [0]) || !root.directory {
            return Err(MediaError::Invalid);
        }
        Ok(Self {
            blocks,
            root: root.extent,
        })
    }
}

struct Name<'a> {
    base: &'a [u8],
    version: Option<u16>,
}

impl<'a> Name<'a> {
    fn parse(raw: &'a [u8]) -> MediaResult<Self> {
        let (base, version) = if let Some(i) = raw.iter().position(|&c| c == b';') {
            let digits = &raw[i + 1..];
            if digits.is_empty() || digits.len() > 5 || !digits.iter().all(u8::is_ascii_digit) {
                return Err(MediaError::Invalid);
            }
            let n = digits
                .iter()
                .fold(0u32, |n, &c| n * 10 + u32::from(c - b'0'));
            if !(1..=32767).contains(&n) {
                return Err(MediaError::Invalid);
            }
            (&raw[..i], Some(n as u16))
        } else {
            (raw, None)
        };
        if base.is_empty()
            || matches!(base, b"." | b"..")
            || base
                .iter()
                .any(|&c| !(b' '..=b'~').contains(&c) || matches!(c, b'/' | b'\\' | b':'))
        {
            return Err(MediaError::Invalid);
        }
        Ok(Self { base, version })
    }

    fn matches(&self, entry: Self) -> bool {
        self.base.eq_ignore_ascii_case(entry.base)
            && self.version.is_none_or(|v| v == entry.version.unwrap_or(1))
    }
}

fn separator(c: u8) -> bool {
    matches!(c, b'/' | b'\\')
}

fn boot_path(value: &[u8]) -> MediaResult<&[u8]> {
    let i = value
        .iter()
        .position(|&c| c == b':')
        .ok_or(MediaError::Invalid)?;
    let device = &value[..i];
    if !device.eq_ignore_ascii_case(b"cdrom") && !device.eq_ignore_ascii_case(b"cdrom0") {
        return Err(MediaError::Invalid);
    }
    let mut path = &value[i + 1..];
    if path.first().is_some_and(|&c| separator(c)) {
        path = &path[1..];
    }
    if path.len() > MAX_PATH || path.iter().filter(|&&c| separator(c)).count() >= MAX_COMPONENTS {
        return Err(MediaError::Limit);
    }
    for part in path.split(|&c| separator(c)) {
        Name::parse(part)?;
    }
    Ok(path)
}

fn boot_record(mut text: &[u8]) -> MediaResult<(Console, &[u8])> {
    if let Some(end) = text.iter().position(|&c| c == 0) {
        if text[end..].iter().any(|&c| c != 0) {
            return Err(MediaError::Invalid);
        }
        text = &text[..end];
    }
    let mut boot = None;
    for line in text.split(|&c| matches!(c, b'\r' | b'\n')) {
        let line = line.trim_ascii();
        let key_end = line
            .iter()
            .position(|&c| c == b'=' || c.is_ascii_whitespace())
            .unwrap_or(line.len());
        let key = &line[..key_end];
        let console = if key.eq_ignore_ascii_case(b"BOOT") {
            Console::Ps1
        } else if key.eq_ignore_ascii_case(b"BOOT2") {
            Console::Ps2
        } else {
            continue;
        };
        if boot.is_some() {
            return Err(MediaError::Ambiguous);
        }
        let value = line[key_end..]
            .trim_ascii_start()
            .strip_prefix(b"=")
            .ok_or(MediaError::Invalid)?
            .trim_ascii();
        boot = Some((console, boot_path(value)?));
    }
    boot.ok_or(MediaError::Unrecognized)
}

struct Reader<'a, R> {
    disc: &'a mut R,
    /// Readable data-track sectors.
    blocks: u32,
    /// Largest volume the disc can hold, counting later (e.g. CD audio) tracks.
    span: u32,
    policy: DiscPolicy,
    buf: Sector,
    cached: Option<u32>,
}

impl<R: SectorReader> Reader<'_, R> {
    fn sector(&mut self, lba: u32) -> MediaResult<&Sector> {
        if lba >= self.blocks {
            return Err(MediaError::Truncated);
        }
        if self.cached != Some(lba) {
            self.cached = None;
            self.disc.read_user_sector(lba, &mut self.buf)?;
            self.cached = Some(lba);
        }
        Ok(&self.buf)
    }

    fn volume(&mut self) -> MediaResult<Volume> {
        let mut primary: Option<Volume> = None;
        for lba in FIRST_DESCRIPTOR..FIRST_DESCRIPTOR + MAX_DESCRIPTORS {
            if primary.is_some_and(|v| lba >= v.blocks) {
                return Err(MediaError::Invalid);
            }
            let data = self.sector(lba)?;
            if &data[1..6] != b"CD001" {
                return Err(if lba == FIRST_DESCRIPTOR {
                    MediaError::Unrecognized
                } else {
                    MediaError::Invalid
                });
            }
            if data[6] != 1 {
                return Err(MediaError::Unsupported);
            }
            match data[0] {
                0 | 2 | 3 => (),
                1 => {
                    if primary.is_some() {
                        return Err(MediaError::Ambiguous);
                    }
                    let volume = Volume::primary(data)?;
                    if volume.blocks <= lba {
                        return Err(MediaError::Invalid);
                    }
                    if volume.blocks > self.span
                        && (self.policy == DiscPolicy::Strict || volume.blocks > 450_000 - 150)
                    {
                        return Err(MediaError::Truncated);
                    }
                    primary = Some(volume);
                }
                255 => return primary.ok_or(MediaError::Unrecognized),
                _ => return Err(MediaError::Unsupported),
            }
        }
        Err(MediaError::Limit)
    }

    fn find(&mut self, volume: Volume, dir: Extent, name: &[u8]) -> MediaResult<Option<Entry>> {
        let wanted = Name::parse(name)?;
        if dir.blocks() > MAX_DIR_BLOCKS {
            return Err(MediaError::Limit);
        }
        let mut found = None;
        let mut remaining = dir.bytes;
        for n in 0..dir.blocks() {
            let valid = remaining.min(BLOCK as u32);
            remaining -= valid;
            let mut records = &self.sector(dir.lba + n)?[..valid as usize];
            while !records.is_empty() {
                let len = usize::from(records[0]);
                if len == 0 {
                    if records.iter().any(|&c| c != 0) {
                        return Err(MediaError::Invalid);
                    }
                    break;
                }
                let (this, rest) = records.split_at_checked(len).ok_or(MediaError::Invalid)?;
                let id = record_name(this)?;
                if matches!(id, [0] | [1]) {
                    entry(this, id, volume.blocks)?;
                } else if wanted.matches(Name::parse(id)?) {
                    if found.is_some() {
                        return Err(MediaError::Ambiguous);
                    }
                    found = Some(entry(this, id, volume.blocks)?);
                }
                records = rest;
            }
        }
        Ok(found)
    }

    fn resolve(&mut self, volume: Volume, path: &[u8]) -> MediaResult<Extent> {
        let mut dir = volume.root;
        let mut ancestors = [0; MAX_COMPONENTS];
        let mut parts = path.split(|&c| separator(c)).peekable();
        for depth in 0..MAX_COMPONENTS {
            ancestors[depth] = dir.lba;
            let part = parts.next().ok_or(MediaError::Invalid)?;
            let entry = self.find(volume, dir, part)?.ok_or(MediaError::Invalid)?;
            if parts.peek().is_none() {
                return entry.file();
            }
            if !entry.directory || ancestors[..=depth].contains(&entry.extent.lba) {
                return Err(MediaError::Invalid);
            }
            dir = entry.extent;
        }
        Err(MediaError::Limit)
    }

    fn read_at(&mut self, file: Extent, mut offset: u32, mut dst: &mut [u8]) -> MediaResult<()> {
        let len = u32::try_from(dst.len()).map_err(|_| MediaError::Limit)?;
        file.check_range(offset, len)?;
        while !dst.is_empty() {
            let block = self.sector(file.lba + offset / BLOCK as u32)?;
            let start = (offset % BLOCK as u32) as usize;
            let len = dst.len().min(BLOCK - start);
            dst[..len].copy_from_slice(&block[start..start + len]);
            dst = &mut dst[len..];
            offset += len as u32;
        }
        Ok(())
    }

    fn psx(&mut self, file: Extent) -> MediaResult<Option<Region>> {
        file.check_range(0, BLOCK as u32)?;
        let header = self.sector(file.lba)?;
        if !header.starts_with(b"PS-X EXE") {
            return Err(MediaError::Invalid);
        }
        let payload = le32(header, 0x1c);
        let region = Region::from_exe_header(header);
        if payload == 0 {
            return Err(MediaError::Invalid);
        }
        file.check_range(BLOCK as u32, payload)?;
        self.sector(file.lba + 1 + (payload - 1) / BLOCK as u32)?;
        Ok(region)
    }

    fn elf(&mut self, file: Extent) -> MediaResult<()> {
        let (_, _, _, load_end) = elf_headers(file, |at, dst| self.read_at(file, at, dst))?;
        self.sector(file.lba + (load_end - 1) / BLOCK as u32)?;
        Ok(())
    }

    fn boot(
        &mut self,
        volume: Volume,
        config: Extent,
    ) -> MediaResult<(Console, Extent, Option<Region>, Option<super::DiscSerial>)> {
        if config.bytes > MAX_CONFIG as u32 {
            return Err(MediaError::Limit);
        }
        let mut buf = [0; MAX_CONFIG];
        let text = &mut buf[..config.bytes as usize];
        self.read_at(config, 0, text)?;
        let (console, path) = boot_record(text)?;
        let basename = path
            .rsplit(|&c| separator(c))
            .next()
            .ok_or(MediaError::Invalid)?;
        let parsed = Name::parse(basename)?.base;
        let product_region = Region::from_boot_name(parsed);
        let serial = super::cd::parse_serial(parsed);
        Ok((console, self.resolve(volume, path)?, product_region, serial))
    }
}

pub fn identify(disc: &mut impl SectorReader) -> MediaResult<Console> {
    Ok(identify_boot(disc)?.0)
}

/// Verified console and a territory hint from the boot executable.
/// Prefer the release's product code to the optional SDK region string, which
/// a localized executable can retain from its original Japanese build.
pub fn identify_boot(disc: &mut impl SectorReader) -> MediaResult<(Console, Option<Region>)> {
    DiscPolicy::Strict.identify_boot(disc)
}

/// The validated boot record, including the executable extent in the data track.
pub struct BootRecord {
    pub console: Console,
    pub region: Option<Region>,
    pub serial: Option<super::DiscSerial>,
    pub executable_lba: u32,
    pub executable_bytes: u32,
}

impl DiscPolicy {
    pub fn identify_boot(
        self,
        disc: &mut impl SectorReader,
    ) -> MediaResult<(Console, Option<Region>)> {
        let record = self.boot_record(disc)?;
        Ok((record.console, record.region))
    }

    pub fn boot_record(self, disc: &mut impl SectorReader) -> MediaResult<BootRecord> {
        let mut reader = Reader {
            policy: self,
            blocks: disc.sector_count(),
            span: disc.disc_span().max(disc.sector_count()),
            disc,
            buf: [0; BLOCK],
            cached: None,
        };
        let volume = reader.volume()?;
        let (console, executable, product_region, serial) =
            match reader.find(volume, volume.root, b"SYSTEM.CNF")? {
                Some(entry) => reader.boot(volume, entry.file()?)?,
                None => {
                    let fallback = reader.find(volume, volume.root, b"PSX.EXE")?;
                    let file = fallback.ok_or(MediaError::Unrecognized)?.file()?;
                    (Console::Ps1, file, None, None)
                }
            };
        let region = match console {
            Console::Ps1 => {
                let header_region = reader.psx(executable)?;
                product_region.or(header_region)
            }
            Console::Ps2 => {
                if volume.blocks > reader.span {
                    return Err(MediaError::Truncated);
                }
                reader.elf(executable)?;
                product_region
            }
        };
        Ok(BootRecord {
            console,
            region,
            serial,
            executable_lba: executable.lba,
            executable_bytes: executable.bytes,
        })
    }
}

/// A PT_LOAD in the original ELF address space.
#[derive(Clone, Debug)]
pub struct ElfSegment {
    pub offset: u32,
    pub address: u32,
    pub file_size: u32,
    pub memory_size: u32,
    pub flags: u32,
}

pub struct ElfImage {
    pub entry: u32,
    pub gp: u32,
    pub segments: Vec<ElfSegment>,
    pub bytes: Vec<u8>,
}

fn elf_headers(
    file: Extent,
    mut read: impl FnMut(u32, &mut [u8]) -> MediaResult<()>,
) -> MediaResult<(u32, u32, Vec<ElfSegment>, u32)> {
    file.check_range(0, 52)?;
    let mut header = [0; 52];
    read(0, &mut header)?;
    let h = &header;
    if !h.starts_with(b"\x7fELF") || h[6] != 1 || le32(h, 20) != 1 || le16(h, 40) != 52 {
        return Err(MediaError::Invalid);
    }
    if h[4] != 1 || h[5] != 1 || le16(h, 16) != 2 || le16(h, 18) != 8 {
        return Err(MediaError::Unsupported);
    }
    let phoff = le32(h, 28);
    let phnum = le16(h, 44);
    if phnum > MAX_PROGRAM_HEADERS {
        return Err(MediaError::Limit);
    }
    if phnum == 0 || phoff < 52 || le16(h, 42) != 32 {
        return Err(MediaError::Invalid);
    }
    file.check_range(phoff, u32::from(phnum) * 32)?;
    let shoff = le32(h, 32);
    let shnum = le16(h, 48);
    let shstrndx = le16(h, 50);
    if shnum == 0 {
        if shoff != 0 || shstrndx != 0 || !matches!(le16(h, 46), 0 | 40) {
            return Err(MediaError::Unsupported);
        }
    } else {
        if shoff < 52 || le16(h, 46) != 40 || shstrndx >= shnum {
            return Err(MediaError::Invalid);
        }
        file.check_range(shoff, u32::from(shnum) * 40)?;
    }
    let mut segments = Vec::new();
    let mut load_end = 0;
    let mut gp = 0;
    let mut ph = [0; 32];
    for i in 0..u32::from(phnum) {
        read(phoff + i * 32, &mut ph)?;
        let kind = le32(&ph, 0);
        let offset = le32(&ph, 4);
        let size = le32(&ph, 16);
        if kind != 0 && size != 0 {
            file.check_range(offset, size)?;
        }
        if kind == 0x7000_0000 && size >= 24 {
            let mut reginfo = [0; 24];
            read(offset, &mut reginfo)?;
            gp = le32(&reginfo, 20);
        }
        if kind == 1 {
            segments.push(ElfSegment {
                offset,
                address: le32(&ph, 8),
                file_size: size,
                memory_size: le32(&ph, 20),
                flags: le32(&ph, 24),
            });
            if size > le32(&ph, 20) {
                return Err(MediaError::Invalid);
            }
            if size != 0 {
                load_end = load_end.max(offset + size);
            }
        }
    }
    if load_end == 0 {
        return Err(MediaError::Invalid);
    }

    Ok((le32(h, 24), gp, segments, load_end))
}

impl ElfImage {
    pub fn read(source: &mut impl crate::ReadAt) -> MediaResult<Self> {
        let len = u32::try_from(source.byte_len()).map_err(|_| MediaError::Limit)?;
        if len > 64 << 20 {
            return Err(MediaError::Limit);
        }
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(len as usize)
            .map_err(|_| MediaError::Limit)?;
        bytes.resize(len as usize, 0);
        for (n, chunk) in bytes.chunks_mut(65536).enumerate() {
            source.read_exact_at(n as u64 * 65536, chunk)?;
        }
        let (entry, gp, segments, _) = elf_headers(Extent { lba: 0, bytes: len }, |at, dst| {
            dst.copy_from_slice(&bytes[at as usize..][..dst.len()]);
            Ok(())
        })?;
        if entry & 3 != 0
            || !segments.iter().any(|s| {
                s.flags & 1 != 0
                    && entry >= s.address
                    && s.file_size.saturating_sub(entry - s.address) >= 4
            })
        {
            return Err(MediaError::Invalid);
        }
        for s in &segments {
            if !matches!(s.address >> 28, 0 | 2 | 3 | 8 | 10)
                || (s.address & 0x0fff_ffff)
                    .checked_add(s.memory_size)
                    .is_none_or(|end| end > 32 << 20)
            {
                return Err(MediaError::Invalid);
            }
        }
        Ok(Self {
            entry,
            gp,
            segments,
            bytes,
        })
    }
}

/// Some dual-layer dumps contain a separate ISO volume on each layer.
/// A short first volume alone can also mean trailing padding. Require a
/// second primary descriptor at the inferred boundary before trusting it.
pub(super) fn layer_break(disc: &mut impl SectorReader) -> Option<u32> {
    let mut data = [0; BLOCK];
    let total = disc.sector_count();
    let mut base = 0u32;
    let mut first = None;
    for _ in 0..2 {
        let at = base.checked_add(FIRST_DESCRIPTOR)?;
        if at >= total {
            return None;
        }
        disc.read_user_sector(at, &mut data).ok()?;
        if &data[..7] != b"\x01CD001\x01" {
            return None;
        }
        let blocks = Volume::primary(&data).ok()?.blocks;
        if !(FIRST_DESCRIPTOR + 1..=crate::SINGLE_LAYER_DVD_MAX_SECTORS).contains(&blocks)
            || blocks > total - base
        {
            return None;
        }
        first.get_or_insert(blocks);
        base += blocks;
    }
    first
}
