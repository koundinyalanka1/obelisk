use super::*;

struct Memory(Vec<u8>);

impl ReadAt for Memory {
    fn byte_len(&self) -> u64 {
        self.0.len() as u64
    }

    fn read_exact_at(&mut self, offset: u64, dst: &mut [u8]) -> MediaResult<()> {
        let start = usize::try_from(offset).map_err(|_| MediaError::Truncated)?;
        let src = self
            .0
            .get(start..)
            .and_then(|s| s.get(..dst.len()))
            .ok_or(MediaError::Truncated)?;
        dst.copy_from_slice(src);
        Ok(())
    }
}

fn put<const N: usize>(bytes: &mut [u8], offset: usize, value: [u8; N]) {
    bytes[offset..offset + N].copy_from_slice(&value);
}

fn header(unit: u32, hunk: u32, units: u32) -> Vec<u8> {
    let mut image = vec![0; HEADER_SIZE];
    put(&mut image, 0, *b"MComprHD");
    put(&mut image, 8, (HEADER_SIZE as u32).to_be_bytes());
    put(&mut image, 12, 5u32.to_be_bytes());
    put(
        &mut image,
        32,
        (u64::from(units) * u64::from(unit)).to_be_bytes(),
    );
    put(&mut image, 56, hunk.to_be_bytes());
    put(&mut image, 60, unit.to_be_bytes());
    image
}

type Record<'a> = (&'a [u8; 4], &'a [u8]);
const DVD: Record<'_> = (b"DVD ", b"\0");

fn metadata(image: &mut Vec<u8>, records: &[Record<'_>]) {
    let mut pointer = 48;
    for &(tag, data) in records {
        let offset = image.len();
        put(image, pointer, (offset as u64).to_be_bytes());
        image.extend_from_slice(tag);
        image.extend_from_slice(&(0x0100_0000 | data.len() as u32).to_be_bytes());
        image.extend_from_slice(&[0; 8]);
        image.extend_from_slice(data);
        pointer = offset + 8;
    }
}

fn raw(unit: u32, per_hunk: u32, units: u32, records: &[Record<'_>]) -> (Vec<u8>, usize) {
    let hunk = per_hunk * unit;
    let count = units.div_ceil(per_hunk) as usize;
    let mut image = header(unit, hunk, units);
    put(&mut image, 40, (HEADER_SIZE as u64).to_be_bytes());
    image.resize(HEADER_SIZE + count * 4, 0);
    metadata(&mut image, records);
    let start = image.len().next_multiple_of(hunk as usize);
    let first = start / hunk as usize;
    image.resize(start + count * hunk as usize, 0);
    for i in 0..count {
        put(
            &mut image,
            HEADER_SIZE + i * 4,
            ((first + i) as u32).to_be_bytes(),
        );
    }
    for (i, frame) in image[start..].chunks_exact_mut(unit as usize).enumerate() {
        frame.fill(i as u8 + 1);
    }
    (image, start)
}

fn open(image: Vec<u8>) -> MediaResult<ChdDisc<Memory>> {
    ChdDisc::open(Memory(image), DiscPolicy::Strict)
}

fn rejects(image: Vec<u8>, reason: MediaError) {
    assert_eq!(open(image).err(), Some(reason));
}

fn read(disc: &mut ChdDisc<Memory>, lba: u32) -> MediaResult<Sector> {
    let mut sector = [0; 2048];
    disc.read_user_sector(lba, &mut sector)?;
    Ok(sector)
}

#[test]
fn header_and_allocation_limits_precede_decoder() {
    let (base, _) = raw(DVD_UNIT, 1, 2, &[DVD]);
    for (offset, value, reason) in [
        (8, 120u32, MediaError::Invalid),
        (12, 4, MediaError::Unsupported),
        (56, 0, MediaError::Invalid),
        (56, DVD_UNIT + 1, MediaError::Invalid),
        (56, 513 * 1024, MediaError::Limit),
        (60, 512, MediaError::Unsupported),
    ] {
        let mut image = base.clone();
        put(&mut image, offset, value.to_be_bytes());
        rejects(image, reason);
    }
    let mut image = base.clone();
    image[104] = 1;
    rejects(image, MediaError::Unsupported);
    for (codecs, map_entry) in [([0; 4], 4), (*b"zlib", 12)] {
        let mut image = base.clone();
        put(&mut image, 16, codecs);
        let hunks = (32 * 1024 * 1024u64) / map_entry + 1;
        put(&mut image, 32, (hunks * u64::from(DVD_UNIT)).to_be_bytes());
        rejects(image, MediaError::Limit);
    }
    let mut image = base.clone();
    put(&mut image, 16, *b"zlib");
    put(
        &mut image,
        HEADER_SIZE,
        (32 * 1024 * 1024 + 1u32).to_be_bytes(),
    );
    rejects(image, MediaError::Limit);
    let mut image = base.clone();
    put(&mut image, 32, u64::MAX.to_be_bytes());
    rejects(image, MediaError::Invalid);
    let mut image = base;
    put(&mut image, 40, u64::MAX.to_be_bytes());
    rejects(image, MediaError::Invalid);
}

#[test]
fn sparse_hunks_short_final_hunk_and_bad_disk_extents() {
    let (mut image, _) = raw(DVD_UNIT, 2, 3, &[DVD]);
    put(&mut image, HEADER_SIZE, [0; 4]);
    let mut disc = open(image.clone()).unwrap();
    assert_eq!(disc.sector_count(), 3);
    assert_eq!(read(&mut disc, 0), Ok([0; 2048]));
    assert_eq!(read(&mut disc, 2), Ok([3; 2048]));
    assert_eq!(read(&mut disc, 3), Err(MediaError::Truncated));
    image.pop();
    rejects(image, MediaError::Truncated);
    let (mut image, start) = raw(DVD_UNIT, 1, 1, &[DVD]);
    let record = image[HEADER_SIZE + 4..HEADER_SIZE + 4 + 17].to_vec();
    put(&mut image, 48, (start as u64).to_be_bytes());
    image[start..start + 17].copy_from_slice(&record);
    rejects(image, MediaError::Invalid);
}

#[test]
fn high_physical_offset_shares_one_cached_hunk() {
    struct Far {
        inner: Memory,
        near: u64,
        far: u64,
        reads: u32,
    }

    impl ReadAt for Far {
        fn byte_len(&self) -> u64 {
            self.far + (self.inner.byte_len() - self.near)
        }

        fn read_exact_at(&mut self, offset: u64, dst: &mut [u8]) -> MediaResult<()> {
            if offset >= self.far {
                self.reads += 1;
                self.inner
                    .read_exact_at(self.near + (offset - self.far), dst)
            } else {
                self.inner.read_exact_at(offset, dst)
            }
        }
    }

    let (mut image, near) = raw(DVD_UNIT, 2, 2, &[DVD]);
    let far = (1u64 << 32) + 8192;
    put(&mut image, HEADER_SIZE, ((far / 4096) as u32).to_be_bytes());
    let mut disc = ChdDisc::open(
        Far {
            inner: Memory(image),
            near: near as u64,
            far,
            reads: 0,
        },
        DiscPolicy::Strict,
    )
    .unwrap();
    let mut dst = [0; 2048];
    disc.read_user_sector(1, &mut dst).unwrap();
    assert_eq!(dst, [2; 2048]);
    disc.read_user_sector(0, &mut dst).unwrap();
    assert_eq!(dst, [1; 2048]);
    assert_eq!(disc.image.inner().file.reads, 1);
}

#[test]
fn metadata_cycles_caps_and_media_tags() {
    let (base, _) = raw(DVD_UNIT, 1, 1, &[DVD]);
    let meta = HEADER_SIZE + 4;
    let mut image = base.clone();
    put(&mut image, meta + 8, (meta as u64).to_be_bytes());
    rejects(image, MediaError::Invalid);
    let mut image = base.clone();
    put(&mut image, meta + 4, 1025u32.to_be_bytes());
    rejects(image, MediaError::Limit);
    let mut image = base.clone();
    put(&mut image, meta, *b"GDDD");
    rejects(image, MediaError::Unsupported);
    let mut image = base.clone();
    put(&mut image, 48, 0u64.to_be_bytes());
    rejects(image, MediaError::Unsupported);
    let mut image = base;
    put(&mut image, 16, *b"cdzl");
    rejects(image, MediaError::Unsupported);
    let mut payload = b"TRACK:1 TYPE:AUDIO SUBTYPE:NONE FRAMES:4".to_vec();
    let record: Record<'_> = (b"CHTR", &payload);
    rejects(raw(CD_UNIT, 1, 4, &[record; 100]).0, MediaError::Limit);
    payload.resize(1024, b' ');
    let record: Record<'_> = (b"CHTR", &payload);
    rejects(raw(CD_UNIT, 1, 4, &[record; 65]).0, MediaError::Limit);
}

#[test]
fn stored_and_synthetic_pregaps_with_audio_and_padding() {
    let audio: Record<'_> = (b"CHTR", b"TRACK:1 TYPE:AUDIO SUBTYPE:NONE FRAMES:3\0");
    for (pgtype, first, count) in [("VMODE2_FORM1", 5, 3), ("MODE1", 4, 4)] {
        let text = format!(
            "TRACK:2 TYPE:MODE2_FORM1 SUBTYPE:RW FRAMES:4 PREGAP:1 PGTYPE:{pgtype} PGSUB:NONE POSTGAP:10\0"
        );
        let data: Record<'_> = (b"CHT2", text.as_bytes());
        let (image, _) = raw(CD_UNIT, 2, 8, &[data, audio]);
        let mut disc = open(image).unwrap();
        assert_eq!(disc.sector_count(), count);
        // The leading audio track is outside the span; the postgap is inside it.
        assert_eq!(disc.disc_span(), count + 10);
        for i in 0..count {
            assert_eq!(read(&mut disc, i), Ok([first + i as u8 + 1; 2048]));
        }
    }
}

#[test]
fn later_audio_tracks_extend_the_span_but_not_the_readable_track() {
    let data: Record<'_> = (
        b"CHT2",
        b"TRACK:1 TYPE:MODE1 SUBTYPE:NONE FRAMES:4 PREGAP:0 PGTYPE:MODE1 PGSUB:NONE POSTGAP:2\0",
    );
    // Track 2 stores its 2-frame pregap inside FRAMES; track 3's 5-frame pregap
    // and 1-frame postgap are timeline-only.
    let stored: Record<'_> = (
        b"CHT2",
        b"TRACK:2 TYPE:AUDIO SUBTYPE:NONE FRAMES:6 PREGAP:2 PGTYPE:VAUDIO PGSUB:NONE POSTGAP:0\0",
    );
    let synthetic: Record<'_> = (
        b"CHT2",
        b"TRACK:3 TYPE:AUDIO SUBTYPE:NONE FRAMES:3 PREGAP:5 PGTYPE:AUDIO PGSUB:NONE POSTGAP:1\0",
    );
    let (image, _) = raw(CD_UNIT, 2, 16, &[data, stored, synthetic]);
    let mut disc = open(image).unwrap();
    assert_eq!((disc.sector_count(), disc.disc_span()), (4, 4 + 2 + 6 + 9));
    assert_eq!(read(&mut disc, 3), Ok([4; 2048]));
    assert_eq!(read(&mut disc, 4), Err(MediaError::Truncated));

    let (image, _) = raw(CD_UNIT, 2, 4, &[data]);
    let disc = open(image).unwrap();
    assert_eq!((disc.sector_count(), disc.disc_span()), (4, 6));

    let (image, _) = raw(DVD_UNIT, 2, 6, &[DVD]);
    let disc = open(image).unwrap();
    assert_eq!((disc.sector_count(), disc.disc_span()), (6, 6));
}

#[test]
fn no_track_guessing_or_unaccounted_frames() {
    let first: Record<'_> = (b"CHTR", b"TRACK:1 TYPE:MODE1 SUBTYPE:NONE FRAMES:1");
    let second: Record<'_> = (b"CHTR", b"TRACK:2 TYPE:MODE2_RAW SUBTYPE:NONE FRAMES:1");
    rejects(
        raw(CD_UNIT, 2, 8, &[first, second]).0,
        MediaError::Ambiguous,
    );
    rejects(raw(CD_UNIT, 2, 8, &[first, first]).0, MediaError::Invalid);
    rejects(raw(CD_UNIT, 2, 8, &[first]).0, MediaError::Invalid);
    for (text, reason) in [
        (
            "TRACK:1 TYPE:MODE2_FORM2 SUBTYPE:NONE FRAMES:1",
            MediaError::Unsupported,
        ),
        (
            "TRACK:1 TYPE:AUDIO SUBTYPE:NONE FRAMES:1",
            MediaError::Unsupported,
        ),
        (
            "TRACK:1 TYPE:MODE1 SUBTYPE:OTHER FRAMES:1",
            MediaError::Unsupported,
        ),
        (
            "TRACK:100 TYPE:MODE1 SUBTYPE:NONE FRAMES:1",
            MediaError::Limit,
        ),
        (
            "TRACK:1 TYPE:MODE1 SUBTYPE:NONE FRAMES:-1",
            MediaError::Invalid,
        ),
    ] {
        rejects(raw(CD_UNIT, 1, 4, &[(b"CHTR", text.as_bytes())]).0, reason);
    }
    let text =
        b"TRACK:1 TYPE:MODE1 SUBTYPE:NONE FRAMES:1 PREGAP:2 PGTYPE:VMODE1 PGSUB:NONE POSTGAP:0";
    rejects(
        raw(CD_UNIT, 1, 4, &[(b"CHT2", text)]).0,
        MediaError::Invalid,
    );
}

#[test]
fn raw_cd_payloads_validate_mode_and_form() {
    for (mode, kind, payload) in [(1, "MODE1_RAW", 16), (2, "MODE2_RAW", 24)] {
        let text = format!("TRACK:1 TYPE:{kind} SUBTYPE:NONE FRAMES:4");
        let (mut image, start) = raw(CD_UNIT, 2, 4, &[(b"CHTR", text.as_bytes())]);
        for (i, frame) in image[start..]
            .as_chunks_mut::<{ CD_UNIT as usize }>()
            .0
            .iter_mut()
            .enumerate()
        {
            frame[..24].fill(0);
            frame[1..11].fill(255);
            frame[15] = mode;
            frame[payload..payload + 2048].fill(30 + i as u8);
        }
        let mut disc = open(image.clone()).unwrap();
        assert_eq!(read(&mut disc, 1), Ok([31; 2048]));
        assert_eq!(read(&mut disc, 2), Ok([32; 2048]));
        if mode == 2 {
            image[start + 18] = 0x20;
            assert_eq!(
                read(&mut open(image.clone()).unwrap(), 0),
                Err(MediaError::Invalid)
            );
            image[start + 22] = 0x20;
            assert_eq!(
                read(&mut open(image.clone()).unwrap(), 0),
                Err(MediaError::Unsupported)
            );
        }
        image[start + 15] = 0;
        assert_eq!(read(&mut open(image).unwrap(), 0), Err(MediaError::Invalid));
    }
}

#[derive(Clone, Copy)]
enum Entry {
    Raw(u8),
    DeflatedZeros,
    Ref(u8),
    Parent,
    Codec(u8, u16),
}

fn crc16(bytes: &[u8]) -> u16 {
    let mut crc = 0xffffu16;
    for &b in bytes {
        crc ^= u16::from(b) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x1021
            } else {
                crc << 1
            };
        }
    }
    crc
}

fn bits(out: &mut Vec<bool>, value: u32, width: u8) {
    out.extend((0..width).rev().map(|i| value & (1 << i) != 0));
}

fn packed(entries: &[Entry]) -> (Vec<u8>, usize, usize) {
    let mut image = header(DVD_UNIT, DVD_UNIT, entries.len() as u32);
    put(&mut image, 16, *b"zlib");
    metadata(&mut image, &[DVD]);
    let first = image.len();
    let mut stream = Vec::new();
    for _ in 0..16 {
        bits(&mut stream, 4, 4);
    }
    let mut tail = Vec::new();
    let mut expanded = Vec::new();
    for &entry in entries {
        let offset = image.len();
        let (kind, len, address, crc) = match entry {
            Entry::Raw(fill) => {
                image.resize(offset + DVD_UNIT as usize, fill);
                let crc = crc16(&image[offset..]);
                bits(&mut tail, u32::from(crc), 16);
                (4, DVD_UNIT, offset as u64, crc)
            }
            Entry::DeflatedZeros => {
                let encoded = [
                    0x63, 0x18, 0x05, 0xa3, 0x60, 0x14, 0x8c, 0x82, 0x51, 0x30, 0x0a, 0x46, 0xc1,
                    0x88, 0x03, 0x00,
                ];
                let len = encoded.len() as u32;
                let crc = crc16(&[0; DVD_UNIT as usize]);
                image.extend_from_slice(&encoded);
                bits(&mut tail, len, 16);
                bits(&mut tail, u32::from(crc), 16);
                (0, len, offset as u64, crc)
            }
            Entry::Ref(target) => {
                bits(&mut tail, u32::from(target), 8);
                (5, 0, u64::from(target), 0)
            }
            Entry::Parent => (6, 0, 0, 0),
            Entry::Codec(slot, size) => {
                image.resize(offset + size as usize, 0);
                bits(&mut tail, u32::from(size), 16);
                bits(&mut tail, 0, 16);
                (slot, u32::from(size), offset as u64, 0)
            }
        };
        bits(&mut stream, u32::from(kind), 4);
        expanded.push(kind);
        expanded.extend_from_slice(&len.to_be_bytes()[1..]);
        expanded.extend_from_slice(&address.to_be_bytes()[2..]);
        expanded.extend_from_slice(&crc.to_be_bytes());
    }
    stream.extend(tail);
    stream.resize(stream.len().next_multiple_of(8), false);
    let encoded: Vec<u8> = stream
        .as_chunks::<8>()
        .0
        .iter()
        .map(|byte| byte.iter().fold(0, |n, &b| (n << 1) | u8::from(b)))
        .collect();
    if image.len() == first {
        image.push(0);
    }
    let map = image.len();
    put(&mut image, 40, (map as u64).to_be_bytes());
    image.extend_from_slice(&(encoded.len() as u32).to_be_bytes());
    image.extend_from_slice(&(first as u64).to_be_bytes()[2..]);
    image.extend_from_slice(&crc16(&expanded).to_be_bytes());
    image.extend_from_slice(&[16, 8, 0, 0]);
    image.extend(encoded);
    (image, first, map)
}

#[test]
fn compressed_hunk_uses_bounded_reusable_scratch() {
    let (image, _, _) = packed(&[Entry::DeflatedZeros, Entry::Raw(5), Entry::Ref(0)]);
    let mut disc = open(image).unwrap();
    let scratch = disc.compressed.as_ptr();
    assert_eq!(read(&mut disc, 0), Ok([0; 2048]));
    assert_eq!(read(&mut disc, 1), Ok([5; 2048]));
    assert_eq!(read(&mut disc, 2), Ok([0; 2048]));
    assert_eq!(disc.compressed.len(), 16);
    assert_eq!(disc.compressed.as_ptr(), scratch);
}

#[test]
fn ref_chains_resolve_to_terminal_hunks_and_cache_only_success() {
    use Entry::{Raw, Ref};
    let (mut image, first, _) = packed(&[Ref(1), Ref(3), Raw(7), Ref(2), Raw(9)]);
    image[first + DVD_UNIT as usize] ^= 1;
    let mut disc = open(image).unwrap();
    assert_eq!(read(&mut disc, 0), Ok([7; 2048]));
    assert_eq!(disc.cached, Some(2));
    assert_eq!(read(&mut disc, 1), Ok([7; 2048]));
    assert_eq!(read(&mut disc, 4), Err(MediaError::Invalid));
    assert_eq!(disc.cached, None);
    assert_eq!(read(&mut disc, 3), Ok([7; 2048]));
}

#[test]
fn invalid_maps_fail_open_without_reading_referenced_payloads() {
    use Entry::{Codec, Parent, Raw, Ref};
    for entries in [&[Ref(1), Ref(0)][..], &[Ref(0)], &[Raw(1), Ref(9)]] {
        rejects(packed(entries).0, MediaError::Invalid);
    }
    rejects(packed(&[Raw(1), Parent]).0, MediaError::Unsupported);
    for entry in [Codec(0, 0), Codec(0, 2049), Codec(1, 12)] {
        rejects(packed(&[entry]).0, MediaError::Invalid);
    }
    let (base, _, map) = packed(&[Raw(11)]);
    for (i, value) in [(12, 25), (13, 33), (14, 1), (15, 1)] {
        let mut image = base.clone();
        image[map + i] = value;
        rejects(image, MediaError::Invalid);
    }
    let mut image = base.clone();
    image[map + 10] ^= 1;
    rejects(image, MediaError::Invalid);
    let mut image = base;
    image.pop();
    rejects(image, MediaError::Truncated);
}

#[test]
fn cd_split_sizes_are_checked_before_the_codec() {
    assert_eq!(check_cd_stream(CD_UNIT * 8, &[0, 0, 1, 0, 0]), Ok(()));
    for input in [
        &[][..],
        &[0],
        &[0, 1, 1, 0, 0],
        &[0, 0, 0, 0, 0],
        &[0, 0, 1, 0],
    ] {
        assert_eq!(
            check_cd_stream(CD_UNIT * 8, input),
            Err(MediaError::Invalid)
        );
    }
    assert_eq!(
        check_cd_stream(CD_UNIT * 32, &[0, 0, 0, 0, 0, 0, 1, 0, 0]),
        Ok(())
    );
}

#[test]
fn audio_skips_chd_padding_and_converts_big_endian_stereo() {
    let tracks: &[Record<'_>] = &[
        (b"CHTR", b"TRACK:1 TYPE:MODE1 SUBTYPE:NONE FRAMES:1"),
        (
            b"CHT2",
            b"TRACK:2 TYPE:AUDIO SUBTYPE:NONE FRAMES:3 PREGAP:1 PGTYPE:AUDIO PGSUB:NONE POSTGAP:1",
        ),
    ];
    let (mut image, start) = raw(CD_UNIT, 2, 8, tracks);
    let first = start + 4 * CD_UNIT as usize;
    image[first..first + 4].copy_from_slice(&[0x12, 0x34, 0x98, 0x76]);
    let mut disc = open(image).unwrap();
    let mut sector = [0; 2352];
    assert_eq!(disc.read_cd(2, &mut sector), Ok(crate::SectorFormat::Audio));
    assert_eq!(&sector[..4], &[0x34, 0x12, 0x76, 0x98]);
    assert_eq!(disc.read_cd(1, &mut sector), Ok(crate::SectorFormat::Audio));
    assert_eq!(sector, [0; 2352]);
    assert_eq!(disc.read_cd(5, &mut sector), Ok(crate::SectorFormat::Audio));
    assert_eq!(sector, [0; 2352]);
    assert!(disc.read_cd(6, &mut sector).is_err());
}

#[test]
fn incomplete_disc_can_join_an_address_verified_split_without_reading_chd_padding() {
    let records: [Record; 2] = [
        (b"CHTR", b"TRACK:1 TYPE:MODE1_RAW SUBTYPE:NONE FRAMES:19"),
        (b"CHTR", b"TRACK:2 TYPE:MODE1_RAW SUBTYPE:NONE FRAMES:18"),
    ];
    let (mut image, start) = raw(CD_UNIT, 4, 40, &records);
    let stored = |lba: usize| start + (lba + usize::from(lba >= 19)) * CD_UNIT as usize;
    for lba in 0..37 {
        let at = stored(lba);
        put(&mut image, at, crate::SYNC);
        let frame = (lba + 150) % 75;
        put(
            &mut image,
            at + 12,
            [0, 2, ((frame / 10) * 16 + frame % 10) as u8, 1],
        );
    }
    let pvd = stored(16) + 16;
    put(&mut image, pvd, *b"\x01CD001\x01");
    put(&mut image, pvd + 80, 120u32.to_le_bytes());
    put(&mut image, pvd + 84, 120u32.to_be_bytes());
    rejects(image.clone(), MediaError::Ambiguous);
    let open_partial = |bytes| ChdDisc::open(Memory(bytes), DiscPolicy::AllowIncompletePs1);
    let mut disc = open_partial(image.clone()).unwrap();
    assert_eq!(disc.toc().starts(), &[0, 19]);
    assert_eq!(disc.sector_count(), 37);
    assert_eq!(read(&mut disc, 18).unwrap(), [19; 2048]);
    assert_eq!(read(&mut disc, 19).unwrap(), [21; 2048]);
    assert_eq!(read(&mut disc, 37), Err(MediaError::Truncated));
    let mut restarted = image.clone();
    restarted[stored(19) + 14] = 0;
    assert_eq!(open_partial(restarted).err(), Some(MediaError::Ambiguous));
    put(&mut image, stored(35) + 17, *b"CD001");
    assert_eq!(open_partial(image).err(), Some(MediaError::Ambiguous));
}

#[test]
fn complete_split_volume_boot_sectors_span_three_tracks_in_strict_mode() {
    let records: [Record; 3] = [
        (b"CHTR", b"TRACK:1 TYPE:MODE2_RAW SUBTYPE:NONE FRAMES:15"),
        (b"CHTR", b"TRACK:2 TYPE:MODE2_RAW SUBTYPE:NONE FRAMES:5"),
        (b"CHTR", b"TRACK:3 TYPE:MODE2_RAW SUBTYPE:NONE FRAMES:17"),
    ];
    let (mut image, start) = raw(CD_UNIT, 4, 44, &records);
    let stored = |lba: usize| {
        start + (lba + usize::from(lba >= 15) + 3 * usize::from(lba >= 20)) * CD_UNIT as usize
    };
    for lba in 0..37 {
        let at = stored(lba);
        put(&mut image, at, crate::SYNC);
        put(
            &mut image,
            at + 12,
            [0, 2, ((lba / 10) * 16 + lba % 10) as u8, 2],
        );
        put(&mut image, at + 16, [0; 8]);
    }
    let pvd = stored(16) + 24;
    put(&mut image, pvd, *b"\x01CD001\x01");
    put(&mut image, pvd + 80, 37u32.to_le_bytes());
    put(&mut image, pvd + 84, 37u32.to_be_bytes());
    let mut disc = open(image).unwrap();
    assert_eq!(disc.toc().starts(), &[0, 15, 20]);
    assert_eq!(disc.toc().leadout(), 37);
    assert_eq!(read(&mut disc, 19).unwrap(), [21; 2048]);
    assert_eq!(read(&mut disc, 20).unwrap(), [25; 2048]);
}

#[test]
fn controller_hunk_cache_promotes_hits_and_evicts_the_older_root() {
    let (image, _) = raw(
        CD_UNIT,
        2,
        8,
        &[(b"CHTR", b"TRACK:1 TYPE:MODE1 SUBTYPE:NONE FRAMES:8")],
    );
    let mut disc = open(image).unwrap();
    let mut dst = [0; 2352];
    assert!(disc.cached_cd(0, &mut dst).is_none());
    for lba in [0, 2] {
        disc.read_cd(lba, &mut dst).unwrap();
    }
    disc.cached_cd(1, &mut dst).unwrap().unwrap();
    assert_eq!(dst[..2048], [2; 2048]);
    disc.read_cd(4, &mut dst).unwrap();
    assert!(disc.cached_cd(3, &mut dst).is_none());
    disc.cached_cd(0, &mut dst).unwrap().unwrap();
    assert_eq!(dst[..2048], [1; 2048]);
}

#[test]
fn cooked_chd_uses_disc_layout_for_the_drive_type() {
    // A DVD-tagged container can hold the 2048-byte payloads of a CD.
    let (mut image, start) = raw(DVD_UNIT, 2, 40, &[DVD]);
    assert!(open(image.clone()).unwrap().dvd()); // no ISO volume
    put(&mut image, start + 16 * 2048, *b"\x01CD001\x01");
    put(&mut image, start + 17 * 2048, *b"\xffCD001\x01");
    let mut disc = open(image.clone()).unwrap();
    assert!(!disc.dvd());
    assert_eq!(read(&mut disc, 39).unwrap(), [40; 2048]);
    assert_eq!(disc.toc().leadout(), 40);
    for marker in [*b"\x00NSR02\x01", *b"\x00NSR03\x01"] {
        put(&mut image, start + 18 * 2048, *b"\x00BEA01\x01");
        put(&mut image, start + 19 * 2048, marker);
        assert!(open(image.clone()).unwrap().dvd());
    }
}
