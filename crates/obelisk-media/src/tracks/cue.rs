use std::ffi::{CStr, CString};
use std::str;

use super::{
    MediaError, MediaResult, Mode, RAW_SIZE, ReadAt, SECTOR_SIZE, SectorReader, Source, Track,
    whole_frames,
};

const MAX_BYTES: usize = 64 * 1024;
const MAX_TRACKS: usize = 99;

struct CueTrack {
    mode: Option<Mode>,
    /// A `PREGAP` command's frames: on the disc timeline, not in the file.
    synthetic_gap: Option<u64>,
    index00: Option<u64>,
    index01: Option<u64>,
}

impl CueTrack {
    fn stride(&self) -> u64 {
        self.mode.map_or(RAW_SIZE as u64, Mode::stride)
    }

    fn set_index(&mut self, fields: &str) -> MediaResult<()> {
        let (number, position) = two_fields(fields)?;
        let frame = timestamp(position)?;
        if self.index01.is_some() {
            return Err(MediaError::Invalid);
        }
        match number {
            "00" if self.index00.is_none() => self.index00 = Some(frame),
            "01" if self.index00.is_none_or(|n| n < frame) => self.index01 = Some(frame),
            _ => return Err(MediaError::Invalid),
        }
        Ok(())
    }

    fn set_pregap(&mut self, duration: &str) -> MediaResult<()> {
        if self.synthetic_gap.is_some() || self.index00.is_some() || self.index01.is_some() {
            return Err(MediaError::Invalid);
        }
        self.synthetic_gap = Some(timestamp(duration)?);
        Ok(())
    }
}

struct CueFile<'a> {
    name: &'a str,
    tracks: Vec<CueTrack>,
}

struct FileLayout {
    frames: u64,
    /// The data track's mode and `[INDEX 01, end)` frames, if this file holds it.
    data: Option<(Mode, u64, u64)>,
}

impl CueFile<'_> {
    fn layout(&self, bytes: u64) -> MediaResult<FileLayout> {
        let first = self.tracks.first().ok_or(MediaError::Invalid)?;
        let frames = whole_frames(bytes, first.stride())?;
        let mut end = frames;
        let mut data = None;
        for track in self.tracks.iter().rev() {
            let start = track.index01.ok_or(MediaError::Invalid)?;
            if start >= frames {
                return Err(MediaError::Truncated);
            }
            if start >= end {
                return Err(MediaError::Invalid);
            }
            if let Some(mode) = track.mode {
                data = Some((mode, start, end));
            }
            end = track.index00.unwrap_or(start);
        }
        Ok(FileLayout { frames, data })
    }
}

fn command(line: &str) -> (&str, &str) {
    let line = line.trim_ascii();
    let split = line
        .find(|c: char| c.is_ascii_whitespace())
        .unwrap_or(line.len());
    let (keyword, rest) = line.split_at(split);
    (keyword, rest.trim_ascii_start())
}

fn metadata(keyword: &str) -> bool {
    [
        "REM",
        "TITLE",
        "PERFORMER",
        "SONGWRITER",
        "CATALOG",
        "ISRC",
        "FLAGS",
    ]
    .iter()
    .any(|key| keyword.eq_ignore_ascii_case(key))
}

fn looks_like_sheet(text: &str) -> bool {
    let (keyword, _) = command(text.strip_prefix('\u{feff}').unwrap_or(text));
    keyword.eq_ignore_ascii_case("FILE") || metadata(keyword)
}

fn two_fields(s: &str) -> MediaResult<(&str, &str)> {
    let mut fields = s.split_ascii_whitespace();
    match (fields.next(), fields.next(), fields.next()) {
        (Some(a), Some(b), None) => Ok((a, b)),
        _ => Err(MediaError::Invalid),
    }
}

fn two_digits(s: &str) -> MediaResult<u8> {
    match s.as_bytes() {
        [a, b] if a.is_ascii_digit() && b.is_ascii_digit() => Ok((a - b'0') * 10 + (b - b'0')),
        _ => Err(MediaError::Invalid),
    }
}

fn timestamp(s: &str) -> MediaResult<u64> {
    let mut fields = s.split(':');
    let (Some(mm), Some(ss), Some(ff), None) =
        (fields.next(), fields.next(), fields.next(), fields.next())
    else {
        return Err(MediaError::Invalid);
    };
    if mm.len() < 2 || !mm.bytes().all(|b| b.is_ascii_digit()) {
        return Err(MediaError::Invalid);
    }
    let seconds = two_digits(ss)?;
    let frames = two_digits(ff)?;
    if seconds >= 60 || frames >= 75 {
        return Err(MediaError::Invalid);
    }
    mm.parse::<u64>()
        .map_err(|_| MediaError::Limit)?
        .checked_mul(60)
        .and_then(|n| n.checked_add(u64::from(seconds)))
        .and_then(|n| n.checked_mul(75))
        .and_then(|n| n.checked_add(u64::from(frames)))
        .ok_or(MediaError::Limit)
}

fn safe_basename(name: &str) -> MediaResult<()> {
    if name.len() > 255 {
        return Err(MediaError::Limit);
    }
    if name.is_empty()
        || name.trim_ascii() != name
        || name.ends_with('.')
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b" ._-+()[],'".contains(&b))
    {
        return Err(MediaError::Invalid);
    }
    let stem = name.split('.').next().unwrap_or(name).trim_end_matches(' ');
    let bytes = stem.as_bytes();
    let device = ["CON", "PRN", "AUX", "NUL"]
        .iter()
        .any(|s| stem.eq_ignore_ascii_case(s));
    let port = bytes.len() == 4
        && bytes[3].is_ascii_digit()
        && (bytes[..3].eq_ignore_ascii_case(b"COM") || bytes[..3].eq_ignore_ascii_case(b"LPT"));
    if device || port {
        return Err(MediaError::Invalid);
    }
    Ok(())
}

fn file_name(fields: &str) -> MediaResult<&str> {
    let (name, format) = if let Some(quoted) = fields.strip_prefix('"') {
        let (name, tail) = quoted.split_once('"').ok_or(MediaError::Invalid)?;
        if !tail.as_bytes().first().is_some_and(u8::is_ascii_whitespace) {
            return Err(MediaError::Invalid);
        }
        (name, tail.trim_ascii())
    } else {
        two_fields(fields)?
    };
    safe_basename(name)?;
    if !format.eq_ignore_ascii_case("BINARY") {
        return Err(MediaError::Unsupported);
    }
    Ok(name)
}

fn track_mode(s: &str) -> MediaResult<Option<Mode>> {
    if s.eq_ignore_ascii_case("AUDIO") {
        Ok(None)
    } else if s.eq_ignore_ascii_case("MODE1/2048") {
        Ok(Some(Mode::Cooked))
    } else if s.eq_ignore_ascii_case("MODE1/2352") {
        Ok(Some(Mode::Mode1))
    } else if s.eq_ignore_ascii_case("MODE2/2352") {
        Ok(Some(Mode::XaForm1))
    } else {
        Err(MediaError::Unsupported)
    }
}

fn parse(text: &str) -> MediaResult<Vec<CueFile<'_>>> {
    if text
        .bytes()
        .any(|b| b.is_ascii_control() && !matches!(b, b'\n' | b'\r' | b'\t'))
    {
        return Err(MediaError::Invalid);
    }
    let mut files: Vec<CueFile<'_>> = Vec::new();
    let mut tracks = 0;
    let mut has_data = false;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    for line in text.split(['\r', '\n']) {
        let (key, rest) = command(line);
        if key.is_empty() || metadata(key) {
            continue;
        }
        if key.eq_ignore_ascii_case("FILE") {
            if files.len() == MAX_TRACKS {
                return Err(MediaError::Limit);
            }
            let name = file_name(rest)?;
            if files.iter().any(|f| f.name.eq_ignore_ascii_case(name)) {
                return Err(MediaError::Unsupported);
            }
            files.push(CueFile {
                name,
                tracks: Vec::new(),
            });
        } else if key.eq_ignore_ascii_case("TRACK") {
            if tracks == MAX_TRACKS {
                return Err(MediaError::Limit);
            }
            let file = files.last_mut().ok_or(MediaError::Invalid)?;
            let (number, kind) = two_fields(rest)?;
            tracks += 1;
            if usize::from(two_digits(number)?) != tracks {
                return Err(MediaError::Invalid);
            }
            let mode = track_mode(kind)?;
            if mode.is_some() {
                if has_data {
                    return Err(MediaError::Ambiguous);
                }
                has_data = true;
            }
            let track = CueTrack {
                mode,
                synthetic_gap: None,
                index00: None,
                index01: None,
            };
            if file
                .tracks
                .first()
                .is_some_and(|t| t.stride() != track.stride())
            {
                return Err(MediaError::Unsupported);
            }
            file.tracks.push(track);
        } else if key.eq_ignore_ascii_case("INDEX") || key.eq_ignore_ascii_case("PREGAP") {
            let track = files
                .last_mut()
                .and_then(|f| f.tracks.last_mut())
                .ok_or(MediaError::Invalid)?;
            if key.eq_ignore_ascii_case("INDEX") {
                track.set_index(rest)?;
            } else {
                track.set_pregap(rest)?;
            }
        } else {
            return Err(MediaError::Unsupported);
        }
    }
    if files.is_empty()
        || files
            .iter()
            .any(|f| f.tracks.is_empty() || f.tracks.iter().any(|t| t.index01.is_none()))
    {
        return Err(MediaError::Invalid);
    }
    if !has_data {
        return Err(MediaError::Unsupported);
    }
    Ok(files)
}

fn separator(b: &u8) -> bool {
    matches!(b, b'/' | b'\\')
}

fn parent_prefix(path: &CStr) -> MediaResult<&[u8]> {
    let bytes = path.to_bytes();
    if bytes.len() > MAX_BYTES {
        return Err(MediaError::Limit);
    }
    let end = bytes.iter().rposition(separator).map_or(0, |n| n + 1);
    let (parent, leaf) = bytes.split_at(end);
    if leaf.is_empty() || leaf.contains(&b':') || leaf.contains(&b'#') {
        return Err(MediaError::Unsupported);
    }
    if bytes.windows(3).any(|w| w == b"://")
        && (parent.ends_with(b"://")
            || leaf.contains(&b'%')
            || bytes.iter().any(|b| matches!(b, b'?' | b'#')))
    {
        return Err(MediaError::Unsupported);
    }
    if (parent.starts_with(b"\\\\") || parent.starts_with(b"//"))
        && parent[2..]
            .split(separator)
            .filter(|p| !p.is_empty())
            .nth(1)
            .is_none()
    {
        return Err(MediaError::Unsupported);
    }
    Ok(parent)
}

fn sibling(parent: &[u8], name: &str) -> MediaResult<CString> {
    let size = parent
        .len()
        .checked_add(name.len() + 1)
        .ok_or(MediaError::Limit)?;
    if size > MAX_BYTES {
        return Err(MediaError::Limit);
    }
    let mut joined = Vec::with_capacity(size);
    joined.extend_from_slice(parent);
    joined.extend_from_slice(name.as_bytes());
    CString::new(joined).map_err(|_| MediaError::Invalid)
}

pub(super) fn open<S: Source>(
    fs: &S,
    path: &CStr,
    mut file: S::File,
    prefix: &[u8],
) -> MediaResult<Track<S::File>> {
    let hint = path
        .to_bytes()
        .last_chunk::<4>()
        .is_some_and(|ext| ext.eq_ignore_ascii_case(b".cue"));
    let len = file.byte_len();
    if len > MAX_BYTES as u64 {
        return Err(
            if hint || str::from_utf8(prefix).is_ok_and(looks_like_sheet) {
                MediaError::Limit
            } else {
                MediaError::Unrecognized
            },
        );
    }
    let mut bytes = vec![0; len as usize];
    file.read_exact_at(0, &mut bytes)?;
    drop(file);
    let text = str::from_utf8(&bytes).map_err(|_| {
        if hint {
            MediaError::Invalid
        } else {
            MediaError::Unrecognized
        }
    })?;
    if !hint && !looks_like_sheet(text) {
        return Err(MediaError::Unrecognized);
    }
    let sheet = parse(text)?;
    let parent = parent_prefix(path)?;
    let mut selected = None;
    let mut timeline = 0u64;
    let mut starts = Vec::new();
    let mut data_track = 0;
    let mut files = Vec::with_capacity(sheet.len());
    let mut audio = Vec::new();
    let mut pregaps = Vec::new();
    for entry in sheet {
        let child = sibling(parent, entry.name)?;
        let file = fs.open(&child)?;
        let layout = entry.layout(file.byte_len())?;
        for (index, track) in entry.tracks.iter().enumerate() {
            let first = track.index01.ok_or(MediaError::Invalid)?;
            let stored = track.index00.unwrap_or(if index == 0 { 0 } else { first });
            let start = timeline.checked_add(stored).ok_or(MediaError::Limit)?;
            pregaps.push(start);
            timeline = timeline
                .checked_add(track.synthetic_gap.unwrap_or(0))
                .ok_or(MediaError::Limit)?;
            if track.mode.is_some() {
                data_track = starts.len();
            } else {
                let end = entry
                    .tracks
                    .get(index + 1)
                    .and_then(|t| t.index00.or(t.index01))
                    .unwrap_or(layout.frames);
                let stored_end = timeline.checked_add(end).ok_or(MediaError::Limit)?;
                audio.push(super::AudioExtent {
                    start,
                    stored_start: timeline.checked_add(stored).ok_or(MediaError::Limit)?,
                    stored_end,
                    end: stored_end,
                    file: files.len(),
                    first_frame: stored,
                });
            }
            starts.push(timeline.checked_add(first).ok_or(MediaError::Limit)?);
        }
        if let Some((mode, first, end)) = layout.data {
            selected = Some((files.len(), mode, first, end));
        }
        files.push(file);
        timeline = timeline
            .checked_add(layout.frames)
            .ok_or(MediaError::Limit)?;
    }
    let (index, mode, first, end) = selected.ok_or(MediaError::Unsupported)?;
    let mut track = Track::from_files(files, index, mode, first, end)?;
    if mode != Mode::Cooked {
        track.read_user_sector(0, &mut [0; SECTOR_SIZE])?;
    }
    track.audio = audio;
    track.toc = crate::DiscToc::from_timeline(&starts, data_track, timeline)?;
    track.toc.set_pregaps(&pregaps);
    Ok(track)
}
