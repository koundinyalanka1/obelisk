use obelisk_media::{
    Console, MediaError, MediaResult, ReadAt, Sector, SectorReader, Source, identify, open_disc,
};
use std::{
    cell::Cell,
    ffi::CStr,
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::{Component, Path, PathBuf},
    rc::Rc,
};

struct FixtureDir {
    root: PathBuf,
    bytes: Rc<Cell<u64>>,
}
struct FixtureFile {
    file: File,
    len: u64,
    bytes: Rc<Cell<u64>>,
}

impl Source for FixtureDir {
    type File = FixtureFile;
    fn open(&self, name: &CStr) -> MediaResult<FixtureFile> {
        let path = Path::new(name.to_str().map_err(|_| MediaError::Invalid)?);
        let mut parts = path.components();
        if !matches!(
            (parts.next(), parts.next()),
            (Some(Component::Normal(_)), None)
        ) {
            return Err(MediaError::Invalid);
        }
        let file = File::open(self.root.join(path)).map_err(|_| MediaError::Io)?;
        let len = file.metadata().map_err(|_| MediaError::Io)?.len();
        Ok(FixtureFile {
            file,
            len,
            bytes: Rc::clone(&self.bytes),
        })
    }
}

impl ReadAt for FixtureFile {
    fn byte_len(&self) -> u64 {
        self.len
    }
    fn read_exact_at(&mut self, offset: u64, dst: &mut [u8]) -> MediaResult<()> {
        self.file
            .seek(SeekFrom::Start(offset))
            .map_err(|_| MediaError::Io)?;
        self.file
            .read_exact(dst)
            .map_err(|_| MediaError::Truncated)?;
        self.bytes.set(self.bytes.get() + dst.len() as u64);
        Ok(())
    }
}

fn verify(source: &FixtureDir, image: &CStr, iso: &CStr, console: Console, span: u32) {
    let mut reference = source.open(iso).unwrap();
    let mut disc = open_disc(source, image).unwrap_or_else(|e| panic!("mount {image:?}: {e:?}"));
    assert_eq!(identify(&mut disc), Ok(console), "identify {image:?}");
    let count = disc.sector_count();
    assert_eq!(disc.disc_span(), span, "{image:?} timeline");
    assert_eq!(u64::from(count) * 2048, reference.byte_len(), "{image:?}");
    let mut expected: Sector = [0; 2048];
    let mut actual: Sector = [0; 2048];
    for lba in (0..count).chain((0..count).rev()) {
        reference
            .read_exact_at(u64::from(lba) * 2048, &mut expected)
            .unwrap();
        disc.read_user_sector(lba, &mut actual)
            .unwrap_or_else(|e| panic!("{image:?} LBA {lba}: {e:?}"));
        assert!(
            expected == actual,
            "{image:?}: sector {lba} differs from {iso:?}"
        );
    }
    assert!(disc.read_user_sector(count, &mut actual).is_err());
    if image.to_bytes().ends_with(b".chd") {
        disc.read_user_sector(0, &mut actual).unwrap();
        let before = source.bytes.get();
        disc.read_user_sector(1, &mut actual).unwrap();
        assert_eq!(source.bytes.get(), before, "{image:?}: reread cached hunk");
        disc.read_user_sector(count - 1, &mut actual).unwrap();
        assert!(
            source.bytes.get() > before,
            "{image:?}: expected a hunk change"
        );
    }
    println!("{image:?}: {console:?}, {count} sectors match {iso:?} in both directions");
}

fn main() {
    let root = std::env::args_os()
        .nth(1)
        .expect("usage: verify_media FIXTURE_DIR")
        .into();
    let source = FixtureDir {
        root,
        bytes: Rc::default(),
    };
    for image in [c"ps1.iso", c"ps1.bin", c"ps1.cue", c"mixed.cue", c"ps1.chd"] {
        verify(&source, image, c"ps1.iso", Console::Ps1, 40);
    }
    for image in [c"ps2.iso", c"ps2.chd"] {
        verify(&source, image, c"ps2.iso", Console::Ps2, 40);
    }
    for image in [
        c"trailing-multi.cue",
        c"trailing-single.cue",
        c"trailing.chd",
    ] {
        verify(&source, image, c"trailing-reference.iso", Console::Ps1, 50);
    }
    let mut orphan = open_disc(&source, c"trailing-data.bin").unwrap();
    assert_eq!(identify(&mut orphan), Err(MediaError::Truncated));
    assert!(matches!(
        open_disc(&source, c"audio-only.cue"),
        Err(MediaError::Unsupported)
    ));
}
