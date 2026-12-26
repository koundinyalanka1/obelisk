use std::collections::BTreeMap;

use super::*;

const ROOT: u32 = 20;
const CNF: u32 = 22;
const EXE: u32 = 24;
const SYSTEM: &[u8] = b"SYSTEM.CNF;1";
const GAME: &[u8] = b"GAME.BIN;1";
const BOOT: &[u8] = b"BOOT = cdrom:\\GAME.BIN;1\r\n";
const BOOT2: &[u8] = b"BOOT2 = cdrom0:\\GAME.BIN;1\r\n";

fn put16(data: &mut [u8], at: usize, n: u16) {
    data[at..at + 2].copy_from_slice(&n.to_le_bytes());
}

fn put32(data: &mut [u8], at: usize, n: u32) {
    data[at..at + 4].copy_from_slice(&n.to_le_bytes());
}

fn dual16(data: &mut [u8], at: usize, n: u16) {
    put16(data, at, n);
    data[at + 2..at + 4].copy_from_slice(&n.to_be_bytes());
}

fn dual32(data: &mut [u8], at: usize, n: u32) {
    put32(data, at, n);
    data[at + 4..at + 8].copy_from_slice(&n.to_be_bytes());
}

fn descriptor(kind: u8) -> Sector {
    let mut block = [0; BLOCK];
    block[0] = kind;
    block[1..6].copy_from_slice(b"CD001");
    block[6] = 1;
    block
}

fn dir_record(name: &[u8], lba: u32, bytes: u32, flags: u8) -> Vec<u8> {
    let len = (33 + name.len()).next_multiple_of(2);
    let mut rec = vec![0; len];
    rec[0] = len as u8;
    dual32(&mut rec, 2, lba);
    dual32(&mut rec, 10, bytes);
    rec[25] = flags;
    dual16(&mut rec, 28, 1);
    rec[32] = name.len() as u8;
    rec[33..33 + name.len()].copy_from_slice(name);
    rec
}

fn append(block: &mut Sector, rec: &[u8]) {
    let mut i = 0;
    while block[i] != 0 {
        i += usize::from(block[i]);
    }
    block[i..i + rec.len()].copy_from_slice(rec);
}

fn dir(lba: u32, parent: u32, entries: &[Vec<u8>]) -> Sector {
    let mut block = [0; BLOCK];
    append(&mut block, &dir_record(&[0], lba, BLOCK as u32, 2));
    append(&mut block, &dir_record(&[1], parent, BLOCK as u32, 2));
    for entry in entries {
        append(&mut block, entry);
    }
    block
}

struct Sparse {
    count: u32,
    /// Later (e.g. CD audio) tracks after the data track; `None` means none.
    span: Option<u32>,
    data: BTreeMap<u32, Sector>,
    reads: Vec<u32>,
}

impl Sparse {
    fn new(count: u32, root: u32) -> Self {
        let mut pvd = descriptor(1);
        dual32(&mut pvd, 80, count);
        dual16(&mut pvd, 120, 1);
        dual16(&mut pvd, 124, 1);
        dual16(&mut pvd, 128, BLOCK as u16);
        dual32(&mut pvd, 132, 10);
        put32(&mut pvd, 140, root - 2);
        pvd[148..152].copy_from_slice(&(root - 1).to_be_bytes());
        pvd[156..190].copy_from_slice(&dir_record(&[0], root, BLOCK as u32, 2));
        pvd[881] = 1;
        let mut little = [0; BLOCK];
        little[0] = 1;
        put32(&mut little, 2, root);
        put16(&mut little, 6, 1);
        let mut big = little;
        big[2..6].copy_from_slice(&root.to_be_bytes());
        big[6..8].copy_from_slice(&1u16.to_be_bytes());
        let data = BTreeMap::from([
            (16, pvd),
            (17, descriptor(255)),
            (root - 2, little),
            (root - 1, big),
        ]);
        Self {
            count,
            span: None,
            data,
            reads: Vec::new(),
        }
    }

    fn place(&mut self, lba: u32, data: &[u8]) {
        for (i, chunk) in data.chunks(BLOCK).enumerate() {
            let mut block = [0; BLOCK];
            block[..chunk.len()].copy_from_slice(chunk);
            self.data.insert(lba + i as u32, block);
        }
    }

    fn block(&mut self, lba: u32) -> &mut Sector {
        self.data.get_mut(&lba).unwrap()
    }

    fn entry(&mut self, lba: u32, name: &[u8]) -> &mut [u8] {
        let block = self.block(lba);
        let mut i = 0;
        loop {
            let len = usize::from(block[i]);
            assert_ne!(len, 0);
            if &block[i + 33..i + 33 + usize::from(block[i + 32])] == name {
                return &mut block[i..i + len];
            }
            i += len;
        }
    }
}

impl SectorReader for Sparse {
    fn sector_count(&self) -> u32 {
        self.count
    }

    fn disc_span(&self) -> u32 {
        self.span.unwrap_or(self.count)
    }

    fn read_user_sector(&mut self, lba: u32, dst: &mut Sector) -> MediaResult<()> {
        assert!(lba < self.count, "out-of-disc read: {lba}");
        self.reads.push(lba);
        dst.copy_from_slice(self.data.get(&lba).ok_or(MediaError::Truncated)?);
        Ok(())
    }
}

fn psx() -> Vec<u8> {
    let mut exe = vec![0; 2 * BLOCK];
    exe[..8].copy_from_slice(b"PS-X EXE");
    put32(&mut exe, 0x10, 0x8001_0000);
    put32(&mut exe, 0x18, 0x8001_0000);
    put32(&mut exe, 0x1c, BLOCK as u32);
    exe
}

fn elf(phoff: usize) -> Vec<u8> {
    let code = phoff + 32;
    let mut exe = vec![0; code + 4];
    exe[..7].copy_from_slice(b"\x7fELF\x01\x01\x01");
    put16(&mut exe, 16, 2);
    put16(&mut exe, 18, 8);
    put32(&mut exe, 20, 1);
    put32(&mut exe, 24, 0x0010_0000);
    put32(&mut exe, 28, phoff as u32);
    put16(&mut exe, 40, 52);
    put16(&mut exe, 42, 32);
    put16(&mut exe, 44, 1);
    put32(&mut exe, phoff, 1);
    put32(&mut exe, phoff + 4, code as u32);
    put32(&mut exe, phoff + 8, 0x0010_0000);
    put32(&mut exe, phoff + 16, 4);
    put32(&mut exe, phoff + 20, 4);
    put32(&mut exe, phoff + 24, 5);
    put32(&mut exe, phoff + 28, 4);
    exe
}

fn flat(console: Console, config: &[u8]) -> Sparse {
    let exe = match console {
        Console::Ps1 => psx(),
        Console::Ps2 => elf(52),
    };
    let mut disc = Sparse::new(64, ROOT);
    let entries = [
        dir_record(SYSTEM, CNF, config.len() as u32, 0),
        dir_record(GAME, EXE, exe.len() as u32, 0),
    ];
    disc.data.insert(ROOT, dir(ROOT, ROOT, &entries));
    disc.place(CNF, config);
    disc.place(EXE, &exe);
    disc
}

#[test]
fn territory_hints_require_a_verified_boot_program() {
    let title = b"Sony Computer Entertainment Inc. for Japan area";
    for (name, expected) in [
        ("sles_038.07", Region::Europe),
        ("SCUS_949.00", Region::NorthAmerica),
        ("SLPS_000.01", Region::Japan),
        ("SLUS_bad.00", Region::Japan), // only the header identifies this one
    ] {
        let config = format!("BOOT = cdrom:\\{name};1\r\n");
        let mut disc = flat(Console::Ps1, config.as_bytes());
        let record = dir_record(name.as_bytes(), EXE, 4096, 0);
        append(disc.block(ROOT), &record);
        disc.block(EXE)[0x4c..0x4c + title.len()].copy_from_slice(title);
        assert_eq!(identify_boot(&mut disc), Ok((Console::Ps1, Some(expected))));
        disc.block(EXE)[0] = 0;
        assert_eq!(identify_boot(&mut disc), Err(MediaError::Invalid));
    }
    assert_eq!(
        identify_boot(&mut flat(Console::Ps1, BOOT)),
        Ok((Console::Ps1, None))
    );
    assert_eq!(
        identify_boot(&mut flat(Console::Ps2, BOOT2)),
        Ok((Console::Ps2, None))
    );
}

#[test]
fn ps1_configuration_spans_sectors_and_names_ignore_case() {
    let mut config = vec![b'#'; BLOCK - 4];
    config.extend_from_slice(b"\r\nbOoT\t = CDroM:gAmE.bIn\r\nVIDEO=NTSC\0\0");
    let mut disc = flat(Console::Ps1, &config);
    assert_eq!(identify(&mut disc), Ok(Console::Ps1));
    assert!(disc.reads.contains(&(CNF + 1)));
    assert!(disc.reads.contains(&(EXE + 1)));
}

#[test]
fn nested_ps2_boot_above_four_gib_with_split_program_header() {
    let hi = (1 << 21) + 17;
    let mut disc = Sparse::new(hi + 20, hi);
    let primary = disc.data.insert(16, descriptor(0)).unwrap();
    disc.data.insert(17, primary);
    disc.data.insert(18, descriptor(2));
    disc.data.insert(19, descriptor(255));
    let config = b"BOOT2X=not-a-key\nboot2=CdRom0:/bin\\Tools/sLeS_123.45;2\n";
    let exe = elf(BLOCK - 16);
    let root = [
        dir_record(b"BIN", hi + 1, BLOCK as u32, 2),
        dir_record(SYSTEM, hi + 3, config.len() as u32, 0),
    ];
    let sub = [dir_record(b"TOOLS", hi + 2, BLOCK as u32, 2)];
    let leaf = [
        dir_record(b"GAME.ELF;1", hi + 4, 64, 0),
        dir_record(b"SLES_123.45;2", hi + 6, exe.len() as u32, 0),
    ];
    disc.data.insert(hi, dir(hi, hi, &root));
    disc.data.insert(hi + 1, dir(hi + 1, hi, &sub));
    disc.data.insert(hi + 2, dir(hi + 2, hi + 1, &leaf));
    disc.place(hi + 3, config);
    disc.place(hi + 6, &exe);
    let record = DiscPolicy::Strict.boot_record(&mut disc).unwrap();
    assert_eq!(record.console, Console::Ps2);
    assert_eq!(record.region, Some(Region::Europe));
    assert_eq!(record.serial, Some((*b"SLES", 12345)));
    assert!(disc.reads.contains(&(hi + 7)));
    assert!(!disc.reads.contains(&(hi + 4)));
    assert!(disc.reads.len() <= 13);
}

#[test]
fn root_fallback_only_applies_when_system_cnf_is_absent() {
    let fallback = dir_record(b"PsX.ExE;1", EXE, (2 * BLOCK) as u32, 0);
    let mut disc = flat(Console::Ps1, b"BOOT2X = cdrom0:/PSX.EXE;1\n");
    append(disc.block(ROOT), &fallback);
    assert_eq!(identify(&mut disc), Err(MediaError::Unrecognized));
    disc.data.insert(ROOT, dir(ROOT, ROOT, &[fallback]));
    assert_eq!(identify(&mut disc), Ok(Console::Ps1));
    disc.block(EXE)[0] = 0;
    assert_eq!(identify(&mut disc), Err(MediaError::Invalid));
    disc.data.insert(ROOT, dir(ROOT, ROOT, &[]));
    assert_eq!(identify(&mut disc), Err(MediaError::Unrecognized));
}

#[test]
fn rejects_conflicting_keys_and_ambiguous_case_or_version_matches() {
    for extra in [BOOT2, BOOT] {
        let config = [BOOT, extra].concat();
        assert_eq!(
            identify(&mut flat(Console::Ps1, &config)),
            Err(MediaError::Ambiguous)
        );
    }
    for (name, config) in [
        (&b"system.cnf;2"[..], BOOT),
        (&b"game.bin"[..], BOOT),
        (&b"game.bin;2"[..], &b"BOOT=cdrom:GAME.BIN"[..]),
    ] {
        let mut disc = flat(Console::Ps1, config);
        append(disc.block(ROOT), &dir_record(name, EXE, 64, 0));
        assert_eq!(identify(&mut disc), Err(MediaError::Ambiguous));
    }
}

#[test]
fn rejects_malformed_paths_and_missing_or_wrong_kind_of_target() {
    for config in [
        &b"BOOT=usb:/GAME.BIN;1"[..],
        b"BOOT cdrom:/GAME.BIN;1",
        b"BOOT=cdrom://GAME.BIN;1",
        b"BOOT=cdrom:/GAME.BIN/",
        b"BOOT=cdrom:/../GAME.BIN;1",
        b"BOOT=cdrom:/GAME.BIN;0",
        b"BOOT=cdrom:/GAME.BIN;32768",
        b"BOOT=cdrom:/GAME.BIN;1oops",
        b"BOOT=cdrom:/GAME.BIN;1\0BOOT2=cdrom0:a",
        b"BOOT=cdrom:/GAME.BIN;2",
        b"BOOT=cdrom:/missing.bin",
        b"BOOT=cdrom:/GAME.BIN/child",
    ] {
        assert_eq!(
            identify(&mut flat(Console::Ps1, config)),
            Err(MediaError::Invalid)
        );
    }
    let mut disc = flat(Console::Ps1, BOOT);
    disc.entry(ROOT, GAME)[25] = 2;
    assert_eq!(identify(&mut disc), Err(MediaError::Invalid));
    let mut disc = flat(Console::Ps1, BOOT);
    disc.entry(ROOT, SYSTEM)[25] = 2;
    assert_eq!(identify(&mut disc), Err(MediaError::Invalid));
    let mut disc = flat(Console::Ps1, b"BOOT=cdrom:LOOP/GAME.BIN");
    append(
        disc.block(ROOT),
        &dir_record(b"LOOP", ROOT, BLOCK as u32, 2),
    );
    assert_eq!(identify(&mut disc), Err(MediaError::Invalid));
}

#[test]
fn descriptors_require_identifier_version_single_primary_and_redundant_fields() {
    for at in [84, 122, 126, 130, 136, 156 + 6, 156 + 14, 156 + 30] {
        let mut disc = flat(Console::Ps1, BOOT);
        disc.block(16)[at] ^= 1;
        assert_eq!(identify(&mut disc), Err(MediaError::Invalid), "offset {at}");
    }
    let mut disc = flat(Console::Ps1, BOOT);
    dual16(disc.block(16), 128, 1024);
    assert_eq!(identify(&mut disc), Err(MediaError::Unsupported));
    let mut disc = flat(Console::Ps1, BOOT);
    disc.block(16)[881] = 2;
    assert_eq!(identify(&mut disc), Err(MediaError::Unsupported));
    let mut disc = flat(Console::Ps1, BOOT);
    put32(disc.block(16), 144, 64);
    assert_eq!(identify(&mut disc), Err(MediaError::Invalid));
    let mut disc = flat(Console::Ps1, BOOT);
    let primary = *disc.block(16);
    disc.data.insert(17, primary);
    assert_eq!(identify(&mut disc), Err(MediaError::Ambiguous));
    disc.data.insert(17, descriptor(255));
    disc.block(17)[6] = 2;
    assert_eq!(identify(&mut disc), Err(MediaError::Unsupported));
    disc.block(17)[1] = 0;
    assert_eq!(identify(&mut disc), Err(MediaError::Invalid));
    disc.block(16)[1] = 0;
    assert_eq!(identify(&mut disc), Err(MediaError::Unrecognized));
}

#[test]
fn extent_bounds_checked_against_both_medium_and_declared_volume() {
    let mut disc = flat(Console::Ps1, BOOT);
    disc.count -= 1;
    assert_eq!(identify(&mut disc), Err(MediaError::Truncated));
    let mut disc = flat(Console::Ps1, BOOT);
    dual32(disc.block(16), 80, EXE + 1);
    assert_eq!(identify(&mut disc), Err(MediaError::Invalid));
    assert!(!disc.reads.contains(&EXE));
    let mut disc = flat(Console::Ps1, BOOT);
    dual32(disc.entry(ROOT, GAME), 2, EXE - 1);
    disc.entry(ROOT, GAME)[1] = 1;
    assert_eq!(identify(&mut disc), Ok(Console::Ps1));
    assert!(!disc.reads.contains(&(EXE - 1)));
    let mut disc = flat(Console::Ps1, BOOT);
    disc.count = u32::MAX;
    dual32(disc.block(16), 80, u32::MAX);
    dual32(disc.entry(ROOT, GAME), 2, u32::MAX - 1);
    assert_eq!(identify(&mut disc), Err(MediaError::Invalid));
    disc.entry(ROOT, GAME)[1] = 2;
    assert_eq!(identify(&mut disc), Err(MediaError::Invalid));
}

#[test]
fn mixed_mode_volume_may_cover_later_tracks_but_reads_stay_in_the_data_track() {
    // PlayStation mastering sets the volume size to the whole disc, so on a
    // disc with CD audio it exceeds the data track (e.g. 292,635 vs 268,934).
    let mut disc = flat(Console::Ps1, BOOT);
    let count = disc.count;
    dual32(disc.block(16), 80, count + 300);
    assert_eq!(identify(&mut disc), Err(MediaError::Truncated));
    let partial = DiscPolicy::AllowIncompletePs1;
    assert_eq!(partial.identify_boot(&mut disc).unwrap().0, Console::Ps1);
    disc.span = Some(count + 299);
    assert_eq!(identify(&mut disc), Err(MediaError::Truncated));
    disc.span = Some(count + 300);
    assert_eq!(identify(&mut disc), Ok(Console::Ps1));
    assert!(disc.reads.iter().all(|&lba| lba < count));

    // A boot file inside the volume but past the data track is never read.
    dual32(disc.entry(ROOT, GAME), 2, count + 10);
    disc.reads.clear();
    assert_eq!(identify(&mut disc), Err(MediaError::Truncated));
    assert!(disc.reads.iter().all(|&lba| lba < count));

    disc.span = Some(count + 299);
    assert_eq!(partial.identify_boot(&mut disc), Err(MediaError::Truncated));

    // A span that cannot hold the declared volume is still a truncated disc.
    let mut disc = flat(Console::Ps2, BOOT2);
    let count = disc.count;
    disc.span = Some(count + 5);
    dual32(disc.block(16), 80, count + 6);
    assert_eq!(identify(&mut disc), Err(MediaError::Truncated));
    assert_eq!(partial.identify_boot(&mut disc), Err(MediaError::Truncated));
}

#[test]
fn directory_record_lengths_flags_and_sector_padding_are_checked() {
    let mut compatible = flat(Console::Ps1, BOOT);
    compatible.entry(ROOT, SYSTEM)[25] = 5;
    compatible.entry(ROOT, GAME)[25] = 5;
    assert_eq!(identify(&mut compatible), Ok(Console::Ps1));
    append(compatible.block(ROOT), &dir_record(GAME, EXE, 4096, 0));
    assert_eq!(identify(&mut compatible), Err(MediaError::Ambiguous));
    for (at, byte, expected) in [
        (0, 32, MediaError::Invalid),
        (0, 45, MediaError::Invalid),
        (32, 0, MediaError::Invalid),
        (32, 200, MediaError::Invalid),
        (45, 1, MediaError::Invalid),
        (25, 0x20, MediaError::Invalid),
        (25, 0x80, MediaError::Unsupported),
        (25, 6, MediaError::Invalid),
        (26, 1, MediaError::Unsupported),
        (27, 1, MediaError::Unsupported),
    ] {
        let mut disc = flat(Console::Ps1, BOOT);
        disc.entry(ROOT, SYSTEM)[at] = byte;
        assert_eq!(identify(&mut disc), Err(expected));
    }
    let mut disc = flat(Console::Ps1, BOOT);
    disc.block(ROOT)[BLOCK - 1] = 1;
    assert_eq!(identify(&mut disc), Err(MediaError::Invalid));
    let mut disc = flat(Console::Ps1, BOOT);
    dual32(disc.block(16), 156 + 10, 99);
    assert_eq!(identify(&mut disc), Err(MediaError::Invalid));
}

#[test]
fn unused_asset_directory_flags_do_not_prevent_boot_file_lookup() {
    let mut disc = flat(Console::Ps1, BOOT);
    append(disc.block(ROOT), &dir_record(b"S0", ROOT + 1, 2048, 7));
    assert_eq!(identify(&mut disc), Ok(Console::Ps1));
    assert!(!disc.reads.contains(&(ROOT + 1)));

    // The same directory must have usable metadata if the boot path enters it.
    let mut disc = flat(Console::Ps1, b"BOOT = cdrom:\\S0\\GAME.EXE;1");
    append(disc.block(ROOT), &dir_record(b"S0", ROOT + 1, 2048, 7));
    assert_eq!(identify(&mut disc), Err(MediaError::Invalid));
    assert!(!disc.reads.contains(&(ROOT + 1)));
}

#[test]
fn directory_search_continues_after_sector_padding_and_rejects_late_duplicate() {
    let mut disc = flat(Console::Ps1, BOOT);
    dual32(disc.block(16), 156 + 10, (2 * BLOCK) as u32);
    let first = [dir_record(SYSTEM, CNF, BOOT.len() as u32, 0)];
    disc.data.insert(ROOT, dir(ROOT, ROOT, &first));
    for id in [&[0][..], &[1][..]] {
        dual32(disc.entry(ROOT, id), 10, (2 * BLOCK) as u32);
    }
    let mut second = [0; BLOCK];
    append(&mut second, &dir_record(GAME, EXE, (2 * BLOCK) as u32, 0));
    disc.data.insert(ROOT + 1, second);
    assert_eq!(identify(&mut disc), Ok(Console::Ps1));
    append(disc.block(ROOT + 1), &first[0]);
    assert_eq!(identify(&mut disc), Err(MediaError::Ambiguous));
}

#[test]
fn caps_descriptor_directory_configuration_path_and_program_table_work() {
    let mut disc = flat(Console::Ps1, BOOT);
    for lba in 16..16 + MAX_DESCRIPTORS {
        disc.data.insert(lba, descriptor(0));
    }
    assert_eq!(identify(&mut disc), Err(MediaError::Limit));
    assert_eq!(disc.reads.len(), MAX_DESCRIPTORS as usize);
    let mut disc = flat(Console::Ps1, BOOT);
    disc.count = ROOT + MAX_DIR_BLOCKS + 1;
    let count = disc.count;
    dual32(disc.block(16), 80, count);
    dual32(
        disc.block(16),
        156 + 10,
        (MAX_DIR_BLOCKS + 1) * BLOCK as u32,
    );
    assert_eq!(identify(&mut disc), Err(MediaError::Limit));
    assert!(!disc.reads.contains(&ROOT));
    let mut disc = flat(Console::Ps1, BOOT);
    dual32(disc.entry(ROOT, SYSTEM), 10, MAX_CONFIG as u32 + 1);
    assert_eq!(identify(&mut disc), Err(MediaError::Limit));
    assert!(!disc.reads.contains(&CNF));
    let mut too_deep = b"cdrom:".to_vec();
    too_deep.extend_from_slice(&b"x/".repeat(MAX_COMPONENTS));
    too_deep.push(b'x');
    assert_eq!(boot_path(&too_deep), Err(MediaError::Limit));
    let mut too_long = b"cdrom:".to_vec();
    too_long.extend_from_slice(&[b'a'; MAX_PATH + 1]);
    assert_eq!(boot_path(&too_long), Err(MediaError::Limit));
    let mut disc = flat(Console::Ps2, BOOT2);
    put16(disc.block(EXE), 44, MAX_PROGRAM_HEADERS + 1);
    assert_eq!(identify(&mut disc), Err(MediaError::Limit));
}

#[test]
fn psx_header_payload_and_cross_console_mismatch() {
    let mut disc = flat(Console::Ps1, BOOT);
    put32(disc.block(EXE), 0x1c, 0);
    assert_eq!(identify(&mut disc), Err(MediaError::Invalid));
    put32(disc.block(EXE), 0x1c, BLOCK as u32 + 1);
    assert_eq!(identify(&mut disc), Err(MediaError::Truncated));
    dual32(disc.entry(ROOT, GAME), 10, BLOCK as u32 - 1);
    assert_eq!(identify(&mut disc), Err(MediaError::Truncated));
    let mut disc = flat(Console::Ps1, BOOT);
    disc.data.remove(&(EXE + 1));
    assert_eq!(identify(&mut disc), Err(MediaError::Truncated));
    assert!(identify(&mut flat(Console::Ps1, BOOT2)).is_err());
    assert!(identify(&mut flat(Console::Ps2, BOOT)).is_err());
}

#[test]
fn elf_requires_little_endian_mips_exec_and_in_file_tables_and_segments() {
    for (at, byte) in [
        (4, 2),
        (5, 2),
        (6, 0),
        (16, 3),
        (18, 3),
        (20, 0),
        (40, 0),
        (42, 0),
        (44, 0),
    ] {
        let mut disc = flat(Console::Ps2, BOOT2);
        disc.block(EXE)[at] = byte;
        assert!(identify(&mut disc).is_err(), "header offset {at}");
    }
    for (at, n, expected) in [
        (28, u32::MAX, MediaError::Truncated),
        (52, 0, MediaError::Invalid),
        (52 + 4, u32::MAX, MediaError::Truncated),
        (52 + 16, 0, MediaError::Invalid),
        (52 + 20, 3, MediaError::Invalid),
    ] {
        let mut disc = flat(Console::Ps2, BOOT2);
        put32(disc.block(EXE), at, n);
        assert_eq!(identify(&mut disc), Err(expected));
    }
    let mut disc = flat(Console::Ps2, BOOT2);
    put32(disc.block(EXE), 32, 88);
    put16(disc.block(EXE), 46, 40);
    put16(disc.block(EXE), 48, 1);
    assert_eq!(identify(&mut disc), Err(MediaError::Truncated));
}

#[test]
fn standalone_elf_rejects_bad_entry_and_overrunning_bss() {
    struct Image(Vec<u8>);
    impl crate::ReadAt for Image {
        fn byte_len(&self) -> u64 {
            self.0.len() as u64
        }
        fn read_exact_at(&mut self, at: u64, dst: &mut [u8]) -> MediaResult<()> {
            dst.copy_from_slice(&self.0[at as usize..][..dst.len()]);
            Ok(())
        }
    }
    let mut file = Image(elf(52));
    put32(&mut file.0, 72, 128);
    let program = ElfImage::read(&mut file).unwrap();
    assert_eq!(program.segments[0].memory_size, 128);
    for (pos, bad) in [
        (24, 0x100004),
        (24, 0x100001),
        (72, u32::MAX),
        (68, 3),
        (68, 5),
        (76, 6),
    ] {
        let mut file = Image(elf(52));
        put32(&mut file.0, pos, bad);
        assert!(ElfImage::read(&mut file).is_err());
    }
}

#[test]
fn layer_boundary_needs_two_consistent_volumes_and_bounded_reads() {
    let split = 2_150_400;
    let mut disc = Sparse::new(split, ROOT);
    disc.count = 4_000_000;
    assert_eq!(layer_break(&mut disc), None);
    let mut second = Sparse::new(disc.count - split, ROOT).data[&16];
    disc.data.insert(split + 16, second);
    assert_eq!(layer_break(&mut disc), Some(split));
    second[84] ^= 1;
    disc.data.insert(split + 16, second);
    assert_eq!(layer_break(&mut disc), None);
    disc.count = split + 16;
    disc.reads.clear();
    assert_eq!(layer_break(&mut disc), None);
    assert_eq!(disc.reads, [16]);
}
