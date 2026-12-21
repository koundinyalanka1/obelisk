use std::cell::RefCell;
use std::fmt::Write as _;

use super::*;

const COOKED: u64 = SECTOR_SIZE as u64;
const RAW: u64 = RAW_SIZE as u64;
const DATA: &str = "FILE data.bin BINARY\nTRACK 01 MODE1/2048\n";

#[derive(Clone)]
struct Image {
    len: u64,
    spans: Vec<(u64, Vec<u8>)>,
}

impl Image {
    fn blank(len: u64) -> Self {
        Self {
            len,
            spans: Vec::new(),
        }
    }

    fn at(mut self, pos: u64, bytes: impl AsRef<[u8]>) -> Self {
        self.spans.push((pos, bytes.as_ref().to_vec()));
        self
    }

    fn bytes(bytes: impl AsRef<[u8]>) -> Self {
        Self::blank(bytes.as_ref().len() as u64).at(0, bytes)
    }

    fn iso(len: u64) -> Self {
        Self::blank(len).at(16 * COOKED, b"\x01CD001\x01")
    }
}

impl ReadAt for Image {
    fn byte_len(&self) -> u64 {
        self.len
    }

    fn read_exact_at(&mut self, offset: u64, dst: &mut [u8]) -> MediaResult<()> {
        assert!(dst.len() <= 64 * 1024);
        let end = offset
            .checked_add(dst.len() as u64)
            .ok_or(MediaError::Truncated)?;
        if end > self.len {
            return Err(MediaError::Truncated);
        }
        dst.fill(0);
        for (base, data) in &self.spans {
            let lo = offset.max(*base);
            let hi = end.min(base.checked_add(data.len() as u64).unwrap());
            if lo < hi {
                dst[(lo - offset) as usize..(hi - offset) as usize]
                    .copy_from_slice(&data[(lo - base) as usize..(hi - base) as usize]);
            }
        }
        Ok(())
    }
}

#[derive(Default)]
struct Files {
    entries: Vec<(&'static CStr, Image)>,
    opened: RefCell<Vec<Vec<u8>>>,
}

impl Files {
    fn new(entries: impl IntoIterator<Item = (&'static CStr, Image)>) -> Self {
        Self {
            entries: entries.into_iter().collect(),
            ..Self::default()
        }
    }
}

impl Source for Files {
    type File = Image;

    fn open(&self, path: &CStr) -> MediaResult<Image> {
        self.opened.borrow_mut().push(path.to_bytes().to_vec());
        self.entries
            .iter()
            .find(|(name, _)| *name == path)
            .map(|(_, file)| file.clone())
            .ok_or(MediaError::Io)
    }
}

fn sheet(fs: &Files, path: &CStr, text: &str) -> MediaResult<Track<Image>> {
    open(fs, path, Image::bytes(text.as_bytes()))
}

fn raw_sector(mode: u8, fill: u8) -> Vec<u8> {
    let mut raw = vec![0xcd; RAW_SIZE];
    raw[..12].copy_from_slice(&SYNC);
    raw[12..15].copy_from_slice(&[0, 2, 0]);
    raw[15] = mode;
    let start = if mode == 2 {
        raw[16..24].copy_from_slice(&[1, 2, 8, 4, 1, 2, 8, 4]);
        24
    } else {
        16
    };
    raw[start..start + SECTOR_SIZE].fill(fill);
    raw
}

fn sector_is(track: &mut Track<Image>, lba: u32, value: u8) {
    let mut dst = [0; SECTOR_SIZE];
    track.read_user_sector(lba, &mut dst).unwrap();
    assert!(
        dst.iter().all(|b| *b == value),
        "wrong payload at LBA {lba}"
    );
}

#[test]
fn cooked_and_raw_signatures_precede_the_name() {
    let fs = Files::default();
    let iso = Image::iso(18 * COOKED)
        .at(0, DATA)
        .at(17 * COOKED, [0x51; SECTOR_SIZE]);
    let mut cooked = open(&fs, c"disc.CUE", iso).unwrap();
    assert_eq!(cooked.sector_count(), 18);
    sector_is(&mut cooked, 17, 0x51);
    for (mode, name) in [(1, c"disc.cue"), (2, c"disc.iso")] {
        let image = Image::blank(2 * RAW)
            .at(0, raw_sector(mode, 0x17))
            .at(RAW, raw_sector(mode, 0xa8));
        let mut track = open(&fs, name, image).unwrap();
        assert_eq!(track.sector_count(), 2);
        sector_is(&mut track, 1, 0xa8);
        sector_is(&mut track, 0, 0x17);
        assert_eq!(
            track.read_user_sector(2, &mut [0; SECTOR_SIZE]),
            Err(MediaError::Truncated)
        );
    }
    assert!(fs.opened.borrow().is_empty());
    assert_eq!(
        open(&fs, c"empty.iso", Image::blank(17 * COOKED)).err(),
        Some(MediaError::Unrecognized)
    );
    let both = Image::iso(128 * RAW).at(0, raw_sector(1, 0));
    assert_eq!(
        open(&fs, c"both.bin", both).err(),
        Some(MediaError::Ambiguous)
    );
}

#[test]
fn cooked_images_are_dvds_only_with_a_udf_bridge_or_beyond_cd_capacity() {
    let fs = Files::default();
    assert!(!open(&fs, c"cd.iso", Image::iso(40 * COOKED)).unwrap().dvd);
    let bridge = Image::iso(40 * COOKED)
        .at(17 * COOKED, b"\x00BEA01\x01")
        .at(18 * COOKED, b"\x00NSR02\x01")
        .at(19 * COOKED, b"\x00TEA01\x01");
    assert!(open(&fs, c"dvd.iso", bridge).unwrap().dvd);
    let large = Image::iso((99 * 60 * 75 + 1) * COOKED);
    assert!(open(&fs, c"large.iso", large).unwrap().dvd);
    let raw = Image::blank(40 * RAW).at(0, raw_sector(1, 0));
    assert!(!open(&fs, c"cd.bin", raw).unwrap().dvd);
}

#[test]
fn every_raw_sector_must_match_the_selected_mode_and_form() {
    let mut sync = raw_sector(2, 2);
    sync[1] = 0;
    let mut duplicate = raw_sector(2, 2);
    duplicate[20] ^= 1;
    let mut form2 = raw_sector(2, 2);
    form2[18] |= 0x20;
    form2[22] |= 0x20;
    for (bad, expected) in [
        (sync, MediaError::Invalid),
        (raw_sector(1, 2), MediaError::Invalid),
        (duplicate, MediaError::Invalid),
        (form2, MediaError::Unsupported),
    ] {
        let image = Image::blank(2 * RAW).at(0, raw_sector(2, 1)).at(RAW, bad);
        let mut track = open(&Files::default(), c"disc", image).unwrap();
        assert_eq!(
            track.read_user_sector(1, &mut [0; SECTOR_SIZE]),
            Err(expected)
        );
    }
    let fs = Files::new([(c"data.bin", Image::bytes(raw_sector(2, 0)))]);
    let text = "FILE data.bin BINARY\nTRACK 01 MODE1/2352\nINDEX 01 00:00:00";
    assert_eq!(
        sheet(&fs, c"data.cue", text).err(),
        Some(MediaError::Invalid)
    );
}

#[test]
fn stored_pregaps_and_trailing_audio_bound_the_file_local_data_track() {
    let mixed = Image::blank(9 * RAW)
        .at(3 * RAW, raw_sector(2, 30))
        .at(4 * RAW, raw_sector(2, 40))
        .at(5 * RAW, raw_sector(2, 50));
    let fs = Files::new([
        (
            c"vfs://library/games/Opening Theme.bin",
            Image::blank(100 * RAW),
        ),
        (c"vfs://library/games/mixed.bin", mixed),
        (c"vfs://library/games/outro.bin", Image::blank(RAW)),
    ]);
    let text = concat!(
        "\u{feff}REM title\r\nfile \"Opening Theme.bin\" binary\r\n",
        " TRACK 01 AUDIO\r\n INDEX 01 00:00:00\r\n",
        "FILE mixed.bin BINARY\n TRACK 02 AUDIO\n INDEX 01 00:00:00\n",
        " TRACK 03 MODE2/2352\n INDEX 00 00:00:01\n INDEX 01 00:00:03\n",
        " TRACK 04 AUDIO\n INDEX 00 00:00:06\n INDEX 01 00:00:07\n",
        "FILE outro.bin BINARY\n TRACK 05 AUDIO\n INDEX 01 00:00:00\n",
    );
    let mut track = sheet(&fs, c"vfs://library/games/disc.iso", text).unwrap();
    assert_eq!(track.sector_count(), 3);
    // Data and track 4 to the end of mixed.bin (9 - 3), then outro.bin. The
    // opening audio file precedes the data track and does not count.
    assert_eq!(track.disc_span(), 7);
    assert_eq!(track.toc.starts(), [0, 100, 103, 107, 109]);
    assert_eq!(track.toc.data_start(), 103);
    sector_is(&mut track, 2, 50);
    sector_is(&mut track, 0, 30);
    assert_eq!(
        track.read_user_sector(3, &mut [0; SECTOR_SIZE]),
        Err(MediaError::Truncated)
    );
}

#[test]
fn synthetic_gaps_do_not_consume_or_subtract_file_bytes() {
    let image = Image::blank(4 * RAW)
        .at(0, raw_sector(1, 10))
        .at(RAW, raw_sector(1, 20));
    let fs = Files::new([(c"D:\\Games\\demo.bin", image)]);
    let text = concat!(
        "FILE demo.bin BINARY\n TRACK 01 MODE1/2352\n PREGAP 00:02:00\n INDEX 01 00:00:00\n",
        " TRACK 02 AUDIO\n PREGAP 00:01:00\n INDEX 01 00:00:02\n",
    );
    let mut track = sheet(&fs, c"D:\\Games\\demo.cue", text).unwrap();
    assert_eq!(track.sector_count(), 2);
    // The data track's own synthetic gap precedes LBA 0; track 2's follows it.
    assert_eq!(track.disc_span(), 4 + 75);
    assert_eq!(track.toc.starts(), [0, 77]);
    sector_is(&mut track, 0, 10);
    sector_is(&mut track, 1, 20);
}

#[test]
fn separate_files_have_independent_strides_and_end_positions() {
    let fs = Files::new([
        (
            c"data.bin",
            Image::blank(4 * COOKED).at(3 * COOKED, [31; SECTOR_SIZE]),
        ),
        (c"audio.bin", Image::blank(RAW)),
    ]);
    let tail = "FILE audio.bin BINARY\nTRACK 02 AUDIO\nINDEX 01 00:00:00";
    let text = format!("{DATA}INDEX 00 00:00:00\nINDEX 01 00:00:01\n{tail}");
    let mut track = sheet(&fs, c"disc.cue", &text).unwrap();
    assert_eq!(track.sector_count(), 3);
    assert_eq!(track.disc_span(), 3 + 1);
    sector_is(&mut track, 2, 31);
}

#[test]
fn redump_style_audio_tracks_extend_the_span_but_not_the_readable_track() {
    // Track 1 data in its own file; each audio file stores its two-second
    // INDEX 00 pregap, as in Redump dumps with CD-DA music.
    let data = |frames: u64| {
        Image::blank(frames * RAW)
            .at(0, raw_sector(2, 10))
            .at(4 * RAW, raw_sector(2, 14))
    };
    let fs = Files::new([
        (c"game (Track 1).bin", data(5)),
        (c"game (Track 2).bin", Image::blank(160 * RAW)),
        (c"game (Track 3).bin", Image::blank(151 * RAW)),
        (c"game.bin", data(12)),
    ]);
    let audio = |n: u8| {
        format!(
            "FILE \"game (Track {n}).bin\" BINARY\n  TRACK {n:02} AUDIO\n    INDEX 00 00:00:00\n    INDEX 01 00:02:00\n"
        )
    };
    let text = format!(
        "FILE \"game (Track 1).bin\" BINARY\n  TRACK 01 MODE2/2352\n    INDEX 01 00:00:00\n{}{}",
        audio(2),
        audio(3)
    );
    let mut track = sheet(&fs, c"game.cue", &text).unwrap();
    assert_eq!(track.sector_count(), 5);
    assert_eq!(track.disc_span(), 5 + 160 + 151);
    sector_is(&mut track, 4, 14);
    assert_eq!(
        track.read_user_sector(5, &mut [0; SECTOR_SIZE]),
        Err(MediaError::Truncated)
    );

    // The same layout in one file: the span runs to the end of that file.
    let single = concat!(
        "FILE game.bin BINARY\n TRACK 01 MODE2/2352\n INDEX 01 00:00:00\n",
        " TRACK 02 AUDIO\n INDEX 00 00:00:05\n INDEX 01 00:00:07\n",
    );
    let mut track = sheet(&fs, c"game.cue", single).unwrap();
    assert_eq!(track.sector_count(), 5);
    assert_eq!(track.disc_span(), 12);
    sector_is(&mut track, 0, 10);

    // A data-only sheet reports exactly its track.
    let alone = "FILE \"game (Track 1).bin\" BINARY\n TRACK 01 MODE2/2352\n INDEX 01 00:00:00\n";
    let track = sheet(&fs, c"game.cue", alone).unwrap();
    assert_eq!((track.sector_count(), track.disc_span()), (5, 5));
}

#[test]
fn malformed_indices_timestamps_and_gaps_fail() {
    let fs = Files::default();
    for body in [
        "",
        "INDEX 00 00:00:00",
        "INDEX 02 00:00:01",
        "INDEX 01 00:00:00\nINDEX 01 00:00:01",
        "INDEX 01 00:00:01\nINDEX 00 00:00:00",
        "INDEX 00 00:00:01\nINDEX 01 00:00:01",
        "INDEX 00 00:00:02\nINDEX 01 00:00:01",
        "INDEX 01 00:60:00",
        "INDEX 01 00:00:75",
        "INDEX 01 0:0:0",
        "INDEX 01 -1:00:00",
        "INDEX 01 00:00:00:01",
        "INDEX 01 00:00:01 extra",
        "PREGAP 00:01:00\nPREGAP 00:01:00\nINDEX 01 00:00:00",
        "INDEX 01 00:00:00\nPREGAP 00:01:00",
    ] {
        let text = format!("{DATA}{body}");
        assert_eq!(
            sheet(&fs, c"disc.cue", &text).err(),
            Some(MediaError::Invalid),
            "{body}"
        );
    }
    let overflow = format!("{DATA}INDEX 01 18446744073709551615:59:74");
    assert_eq!(
        sheet(&fs, c"disc.cue", &overflow).err(),
        Some(MediaError::Limit)
    );
    assert!(fs.opened.borrow().is_empty());
}

#[test]
fn rejects_ambiguous_unsupported_and_overlapping_tracks() {
    let fs = Files::new([(c"data.bin", Image::blank(4 * RAW))]);
    for (tail, expected) in [
        (
            "TRACK 02 MODE2/2352\nINDEX 01 00:00:02",
            MediaError::Ambiguous,
        ),
        (
            "TRACK 02 MODE1/2048\nINDEX 01 00:00:02",
            MediaError::Ambiguous,
        ),
        (
            "TRACK 02 MODE2/2336\nINDEX 01 00:00:02",
            MediaError::Unsupported,
        ),
        (
            "TRACK 02 AUDIO\nINDEX 00 00:00:01\nINDEX 01 00:00:03",
            MediaError::Invalid,
        ),
        ("TRACK 02 AUDIO\nINDEX 01 00:00:04", MediaError::Truncated),
        (
            "FILE DATA.BIN BINARY\nTRACK 02 AUDIO\nINDEX 01 00:00:00",
            MediaError::Unsupported,
        ),
    ] {
        let text = format!("FILE data.bin BINARY\nTRACK 01 MODE1/2352\nINDEX 01 00:00:01\n{tail}");
        assert_eq!(
            sheet(&fs, c"disc.cue", &text).err(),
            Some(expected),
            "{tail}"
        );
    }
    let mixed = format!("{DATA}INDEX 01 00:00:00\nTRACK 02 AUDIO\nINDEX 01 00:00:01");
    assert_eq!(
        sheet(&fs, c"disc.cue", &mixed).err(),
        Some(MediaError::Unsupported)
    );
}

#[test]
fn unsafe_file_names_are_rejected_even_in_an_unused_audio_file() {
    let fs = Files::default();
    for bad in [
        "",
        ".",
        "..",
        ".. ",
        "../other",
        "..\\other",
        "C:track",
        "/root",
        "a/b",
        "a\\b",
        "%2e%2e%2fother",
        "name%252fother",
        "vfs://other",
        "x?doc=y",
        "x#other",
        "NUL.bin",
        "Com1",
        "disc.bin.",
    ] {
        let audio = "TRACK 02 AUDIO\nINDEX 01 00:00:00";
        let text = format!("{DATA}INDEX 01 00:00:00\nFILE \"{bad}\" BINARY\n{audio}");
        assert_eq!(
            sheet(&fs, c"folder/disc.cue", &text).err(),
            Some(MediaError::Invalid),
            "{bad:?}"
        );
    }
    assert!(fs.opened.borrow().is_empty());
}

#[test]
fn invalid_file_and_track_declarations_do_not_open_companions() {
    let fs = Files::default();
    for (text, expected) in [
        ("TRACK 01 AUDIO\nINDEX 01 00:00:00", MediaError::Invalid),
        (
            "FILE data.bin BINARY\nINDEX 01 00:00:00",
            MediaError::Invalid,
        ),
        ("FILE \"unclosed.bin BINARY", MediaError::Invalid),
        ("FILE \"track.bin\"BINARY", MediaError::Invalid),
        ("FILE track.bin WAVE", MediaError::Unsupported),
        (
            "FILE data.bin BINARY\nTRACK 03 MODE1/2352",
            MediaError::Invalid,
        ),
        (
            "FILE audio.bin BINARY\nTRACK 01 AUDIO\nINDEX 01 00:00:00",
            MediaError::Unsupported,
        ),
    ] {
        assert_eq!(
            sheet(&fs, c"disc.cue", text).err(),
            Some(expected),
            "{text}"
        );
    }
    let valid = format!("{DATA}INDEX 01 00:00:00");
    for base in [
        c"content:opaque.cue",
        c"vfs://authority.cue",
        c"vfs://authority/dir%2Fopaque.cue",
        c"https://host/file.cue?doc=/disc.cue",
        c"\\\\host\\share.cue",
    ] {
        assert_eq!(
            sheet(&fs, base, &valid).err(),
            Some(MediaError::Unsupported)
        );
    }
    assert!(fs.opened.borrow().is_empty());
    assert_eq!(
        sheet(&fs, c"missing.cue", &valid).err(),
        Some(MediaError::Io)
    );
}

#[test]
fn sheet_size_and_track_count_are_bounded() {
    let fs = Files::default();
    let huge = Image::blank(64 * 1024 + 1).at(0, DATA);
    assert_eq!(open(&fs, c"disc.cue", huge).err(), Some(MediaError::Limit));
    let mut text = String::from("FILE data.bin BINARY\n");
    for n in 1..=100 {
        writeln!(&mut text, "TRACK {n:02} AUDIO\nINDEX 01 00:00:00").unwrap();
    }
    assert_eq!(
        sheet(&fs, c"disc.cue", &text).err(),
        Some(MediaError::Limit)
    );
    assert!(fs.opened.borrow().is_empty());
}

#[test]
fn partial_frames_and_unrepresentable_extents_fail() {
    let fs = Files::default();
    for image in [
        Image::bytes(SYNC),
        Image::blank(RAW - 1).at(0, raw_sector(1, 0)),
        Image::iso(17 * COOKED - 1),
    ] {
        assert_eq!(open(&fs, c"disc", image).err(), Some(MediaError::Truncated));
    }
    let huge = Image::iso((u64::from(u32::MAX) + 1) * COOKED);
    assert_eq!(open(&fs, c"disc", huge).err(), Some(MediaError::Limit));
    assert_eq!(
        Track::window(Image::blank(u64::MAX), Mode::Mode1, 0, u64::MAX).err(),
        Some(MediaError::Limit)
    );
    let mut shortened = open(&fs, c"disc", Image::iso(18 * COOKED)).unwrap();
    shortened.files[0].len -= 1;
    assert_eq!(
        shortened.read_user_sector(17, &mut [0; SECTOR_SIZE]),
        Err(MediaError::Truncated)
    );
}

#[test]
fn sparse_lbas_and_track_starts_can_both_exceed_four_gib_in_bytes() {
    let pos = (1u64 << 32) + COOKED;
    let image = Image::iso(pos + COOKED).at(pos, [72; SECTOR_SIZE]);
    let mut track = open(&Files::default(), c"disc", image).unwrap();
    sector_is(&mut track, u32::try_from(pos / COOKED).unwrap(), 72);

    let start = 500 * 60 * 75 * RAW;
    let raw = Image::blank(start + 2 * RAW)
        .at(start, raw_sector(2, 41))
        .at(start + RAW, raw_sector(2, 42));
    let fs = Files::new([(c"data.bin", raw)]);
    let text = "FILE data.bin BINARY\nTRACK 01 MODE2/2352\nINDEX 00 499:59:74\nINDEX 01 500:00:00";
    let mut track = sheet(&fs, c"sparse.cue", text).unwrap();
    assert!(track.byte_start > u64::from(u32::MAX));
    assert_eq!(track.sector_count(), 2);
    sector_is(&mut track, 1, 42);
}

#[test]
fn controller_reads_the_full_xa_form2_frame() {
    let mut raw = raw_sector(2, 0x74);
    raw[18] |= 0x20;
    raw[22] |= 0x20;
    raw[2351] = 0x5a;
    let image = Image::blank(2 * RAW).at(0, raw_sector(2, 1)).at(RAW, &raw);
    let mut track = open(&Files::default(), c"disc", image).unwrap();
    let mut dst = [0; RAW_SIZE];
    assert_eq!(track.read_cd(1, &mut dst), Ok(crate::SectorFormat::Mode2));
    assert_eq!(dst.as_slice(), raw);
    assert_eq!(track.read_cd(2, &mut dst), Err(MediaError::Truncated));
}

#[test]
fn audio_keeps_its_file_and_separates_stored_and_synthetic_pregaps() {
    let fs = Files::new([
        (c"data.bin", Image::blank(COOKED)),
        (
            c"a.bin",
            Image::blank(3 * RAW)
                .at(0, [11; RAW_SIZE])
                .at(RAW, [12; RAW_SIZE]),
        ),
        (c"b.bin", Image::blank(RAW).at(0, [19; RAW_SIZE])),
    ]);
    let cue = format!(
        "{DATA}INDEX 01 00:00:00\nFILE a.bin BINARY\nTRACK 02 AUDIO\nPREGAP 00:00:01\nINDEX 00 00:00:00\nINDEX 01 00:00:01\nFILE b.bin BINARY\nTRACK 03 AUDIO\nINDEX 01 00:00:00\n"
    );
    let mut track = sheet(&fs, c"disc.cue", &cue).unwrap();
    let mut bytes = [0; RAW_SIZE];
    for (lba, expected) in [(3, 12), (5, 19), (1, 0), (2, 11)] {
        assert_eq!(
            track.read_cd(lba, &mut bytes),
            Ok(crate::SectorFormat::Audio)
        );
        assert_eq!(bytes, [expected; RAW_SIZE]);
    }
    assert_eq!(track.toc.position(2), (1, 0, 1));
    assert_eq!(track.read_cd(6, &mut bytes), Err(MediaError::Truncated));
    assert!(track.read_user_sector(3, &mut [0; SECTOR_SIZE]).is_err());
}

#[test]
fn controller_readahead_stays_inside_the_track_and_serves_sixteen_sectors() {
    let image = Image::blank(COOKED * 24).at(COOKED * 16, [0xab; 2048]);
    let mut track = Track::window(image, Mode::Cooked, 1, 19).unwrap();
    let mut dst = [0; 2352];
    assert!(track.cached_cd(0, &mut dst).is_none());
    track.read_cd(0, &mut dst).unwrap();
    assert_eq!(track.cached, 0..16);
    track.files[0].spans.clear();
    track.cached_cd(15, &mut dst).unwrap().unwrap();
    assert_eq!(dst[..2048], [0xab; 2048]);
    assert!(track.cached_cd(16, &mut dst).is_none());
    track.read_cd(16, &mut dst).unwrap();
    assert_eq!(track.cached, 16..18);
    assert!(track.cached_cd(18, &mut dst).is_none());
}

#[test]
fn dvd_read_ahead_stops_at_leadout_and_recovers_from_a_short_read() {
    struct DiscFile(Vec<usize>);
    impl ReadAt for DiscFile {
        fn byte_len(&self) -> u64 {
            35 * COOKED
        }
        fn read_exact_at(&mut self, offset: u64, dst: &mut [u8]) -> MediaResult<()> {
            self.0.push(dst.len() / SECTOR_SIZE);
            if offset == 16 * COOKED && dst.len() > SECTOR_SIZE {
                dst.fill(255);
                return Err(MediaError::Truncated);
            }
            for (i, part) in dst.as_chunks_mut::<SECTOR_SIZE>().0.iter_mut().enumerate() {
                part.fill((offset / COOKED) as u8 + i as u8);
            }
            Ok(())
        }
    }
    let mut t = Track::window(DiscFile(Vec::new()), Mode::Cooked, 0, 35).unwrap();
    t.dvd = true;
    let mut sector = [0; SECTOR_SIZE];
    t.read_user_sector(0, &mut sector).unwrap();
    assert!(t.cached.is_empty());
    for n in 0..35 {
        t.stream_dvd(n, &mut sector).unwrap();
        assert!(sector.iter().all(|&v| v == n as u8));
    }
    assert!(t.stream_dvd(35, &mut sector).is_err());
    assert_eq!(t.files[0].0, [1, 16, 16, 1, 16, 2]);
}
