//! UTF-8 M3U disc lists. Every entry is resolved through the same frontend grant as a CUE.
use crate::{
    MediaError, MediaResult, ReadAt, Source,
    paths::{parent_prefix, safe_basename, sibling},
};
use std::ffi::{CStr, CString};

pub fn read_playlist(source: &impl Source, path: &CStr) -> MediaResult<Vec<CString>> {
    let mut file = source.open(path)?;
    if file.byte_len() > 64 * 1024 {
        return Err(MediaError::Limit);
    }
    let mut text = vec![0; file.byte_len() as usize];
    file.read_exact_at(0, &mut text)?;
    parse(path, &text)
}

fn parse(path: &CStr, bytes: &[u8]) -> MediaResult<Vec<CString>> {
    let parent = parent_prefix(path)?;
    let text = std::str::from_utf8(bytes).map_err(|_| MediaError::Invalid)?;
    let mut paths = Vec::new();
    for line in text.trim_start_matches('\u{feff}').lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if paths.len() >= 99 {
            return Err(MediaError::Limit);
        }
        for part in line.split('/') {
            safe_basename(part)?;
        }
        paths.push(sibling(parent, line)?);
    }
    if paths.is_empty() {
        return Err(MediaError::Invalid);
    }
    Ok(paths)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn playlist_resolves_relative_discs_and_rejects_traversal_and_empty_sets() {
        let base = c"vfs://grant/game.m3u";
        let list = parse(base, b"#EXTM3U\r\n\nDisc 1/game.cue\nDisc 2.chd\n").unwrap();
        assert_eq!(list[0].as_c_str(), c"vfs://grant/Disc 1/game.cue");
        assert_eq!(list[1].as_c_str(), c"vfs://grant/Disc 2.chd");
        for bad in [
            "../game",
            "/outside",
            "http://else/file",
            "# comment\n",
            "dir//file",
        ] {
            assert!(parse(base, bad.as_bytes()).is_err());
        }
        assert_eq!(
            parse(base, "disc\n".repeat(100).as_bytes()),
            Err(MediaError::Limit)
        );
    }
}
