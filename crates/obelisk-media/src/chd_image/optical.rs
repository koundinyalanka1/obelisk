use super::map::Header;
use super::{CD_UNIT, DVD_UNIT, MediaError, MediaResult, ReadAt, extent, field, vacant};
use crate::Mode;
use std::ops::Range;
use std::str::{self, SplitAsciiWhitespace};

const MAX_RECORDS: usize = 99;
const MAX_RECORD_BYTES: usize = 1024;
const MAX_METADATA_BYTES: usize = 64 * 1024;

pub(super) struct DataTrack {
    pub(super) first: u32,
    /// Logical LBA and stored frame for each continuation, excluding CHD padding.
    pub(super) continuations: Vec<(u32, u32)>,
    pub(super) count: u32,
    /// Timeline frames from the data track's LBA 0 to the end of the disc.
    pub(super) toc: crate::DiscToc,
    pub(super) mode: Mode,
    pub(super) audio: Vec<crate::cd::AudioExtent>,
}

struct Track {
    number: u32,
    mode: Option<Mode>,
    frames: u32,
    stored_gap: u32,
    postgap: u32,
    timeline_frames: u64,
}

fn token<'a>(tokens: &mut SplitAsciiWhitespace<'a>, prefix: &str) -> MediaResult<&'a str> {
    tokens
        .next()
        .and_then(|s| s.strip_prefix(prefix))
        .filter(|s| !s.is_empty())
        .ok_or(MediaError::Invalid)
}

fn number(value: &str) -> MediaResult<u32> {
    if !value.bytes().all(|b| b.is_ascii_digit()) {
        return Err(MediaError::Invalid);
    }
    value.parse().map_err(|_| MediaError::Invalid)
}

fn mode(value: &str) -> MediaResult<Option<Mode>> {
    match value {
        "MODE1" | "MODE1/2048" | "MODE2_FORM1" | "MODE2/2048" => Ok(Some(Mode::Cooked)),
        "MODE1_RAW" | "MODE1/2352" => Ok(Some(Mode::Mode1)),
        "MODE2_RAW" | "MODE2/2352" => Ok(Some(Mode::XaForm1)),
        "AUDIO" => Ok(None),
        _ => Err(MediaError::Unsupported),
    }
}

fn subcode(value: &str) -> MediaResult<()> {
    match value {
        "NONE" | "RW" | "RW_RAW" => Ok(()),
        _ => Err(MediaError::Unsupported),
    }
}

fn track(payload: &[u8], extended: bool) -> MediaResult<Track> {
    let text = payload.strip_suffix(&[0]).unwrap_or(payload);
    if !text.is_ascii() || text.contains(&0) {
        return Err(MediaError::Invalid);
    }
    let mut tokens = str::from_utf8(text)
        .map_err(|_| MediaError::Invalid)?
        .split_ascii_whitespace();
    let id = number(token(&mut tokens, "TRACK:")?)?;
    if id == 0 {
        return Err(MediaError::Invalid);
    }
    if id > MAX_RECORDS as u32 {
        return Err(MediaError::Limit);
    }
    let data_mode = mode(token(&mut tokens, "TYPE:")?)?;
    subcode(token(&mut tokens, "SUBTYPE:")?)?;
    let frames = number(token(&mut tokens, "FRAMES:")?)?;
    let mut stored_gap = 0;
    let mut postgap = 0;
    let mut timeline_frames = u64::from(frames);
    if extended {
        let pregap = number(token(&mut tokens, "PREGAP:")?)?;
        let pgtype = token(&mut tokens, "PGTYPE:")?;
        if let Some(kind) = pgtype.strip_prefix('V') {
            let _ = mode(kind)?;
            stored_gap = pregap;
        } else {
            let _ = mode(pgtype)?;
            timeline_frames += u64::from(pregap);
        }
        subcode(token(&mut tokens, "PGSUB:")?)?;
        postgap = number(token(&mut tokens, "POSTGAP:")?)?;
        timeline_frames += u64::from(postgap);
    }
    if frames <= stored_gap || tokens.next().is_some() {
        return Err(MediaError::Invalid);
    }
    Ok(Track {
        number: id,
        mode: data_mode,
        frames,
        stored_gap,
        postgap,
        timeline_frames,
    })
}

fn data_track(mut tracks: Vec<Track>, units: u32) -> MediaResult<DataTrack> {
    tracks.sort_unstable_by_key(|track| track.number);
    let mut stored = 0u32;
    let mut timeline = 0u64;
    let mut data: Option<DataTrack> = None;
    let mut starts = Vec::with_capacity(tracks.len());
    let mut data_index = 0;
    let mut audio = Vec::new();
    let mut pregaps = Vec::new();
    for (index, track) in tracks.into_iter().enumerate() {
        if track.number != index as u32 + 1 {
            return Err(MediaError::Invalid);
        }
        pregaps.push(timeline);
        starts.push(
            timeline + track.timeline_frames - u64::from(track.frames) - u64::from(track.postgap)
                + u64::from(track.stored_gap),
        );
        if let Some(mode) = track.mode {
            let count = track.frames - track.stored_gap;
            if let Some(first) = &mut data {
                if index != first.continuations.len() + 1
                    || first.mode != mode
                    || mode == Mode::Cooked
                    || first.first != 0
                    || track.timeline_frames != u64::from(count)
                    || starts[index] != u64::from(first.count)
                    || starts[index] != timeline
                {
                    return Err(MediaError::Ambiguous);
                }
                first.continuations.push((first.count, stored));
                first.count = first.count.checked_add(count).ok_or(MediaError::Limit)?;
            } else {
                data_index = index;
                data = Some(DataTrack {
                    first: stored
                        .checked_add(track.stored_gap)
                        .ok_or(MediaError::Limit)?,
                    continuations: Vec::new(),
                    count,
                    toc: crate::DiscToc::single(count),
                    mode,
                    audio: Vec::new(),
                });
            }
        } else {
            let stored_end = timeline + track.timeline_frames - u64::from(track.postgap);
            audio.push(crate::cd::AudioExtent {
                start: timeline,
                stored_start: stored_end - u64::from(track.frames),
                stored_end,
                end: timeline + track.timeline_frames,
                file: 0,
                first_frame: u64::from(stored),
            });
        }
        let padded = track
            .frames
            .checked_next_multiple_of(4)
            .ok_or(MediaError::Limit)?;
        stored = stored.checked_add(padded).ok_or(MediaError::Limit)?;
        timeline += track.timeline_frames;
    }
    if timeline > u64::from(u32::MAX) {
        return Err(MediaError::Limit);
    }
    if stored != units {
        return Err(MediaError::Invalid);
    }
    let mut data = data.ok_or(MediaError::Unsupported)?;
    data.toc = crate::DiscToc::from_timeline(&starts, data_index, timeline)?;
    data.toc.set_pregaps(&pregaps);
    data.audio = audio;
    Ok(data)
}

pub(super) fn read_layout(
    file: &mut impl ReadAt,
    len: u64,
    header: &Header,
    reserved: &mut Vec<Range<u64>>,
) -> MediaResult<DataTrack> {
    let mut next = header.metadata;
    if next == 0 {
        return Err(MediaError::Unsupported);
    }
    let mut dvd = false;
    let mut tracks = Vec::new();
    let mut records = 0;
    let mut bytes = 0;
    let mut buffer = [0; MAX_RECORD_BYTES];
    while next != 0 {
        if records == MAX_RECORDS {
            return Err(MediaError::Limit);
        }
        let prefix = extent(next, 16, len)?;
        vacant(reserved, &prefix)?;
        let mut meta = [0; 16];
        file.read_exact_at(next, &mut meta)?;
        let size = (u32::from_be_bytes(field(&meta, 4)?) & 0x00ff_ffff) as usize;
        if size == 0 {
            return Err(MediaError::Invalid);
        }
        if size > MAX_RECORD_BYTES || bytes + size > MAX_METADATA_BYTES {
            return Err(MediaError::Limit);
        }
        if meta[4] & !1 != 0 {
            return Err(MediaError::Unsupported);
        }
        let span = extent(next, 16 + size as u64, len)?;
        let slot = vacant(reserved, &span)?;
        reserved.insert(slot, span);
        records += 1;
        bytes += size;
        let payload = &mut buffer[..size];
        file.read_exact_at(prefix.end, payload)?;
        match &meta[..4] {
            b"DVD " if header.geometry.unit == DVD_UNIT => {
                if dvd {
                    return Err(MediaError::Invalid);
                }
                if !matches!(payload, [0]) {
                    return Err(MediaError::Unsupported);
                }
                dvd = true;
            }
            tag @ (b"CHT2" | b"CHTR") if header.geometry.unit == CD_UNIT => {
                tracks.push(track(payload, tag == b"CHT2")?);
            }
            _ => return Err(MediaError::Unsupported),
        }
        next = u64::from_be_bytes(field(&meta, 8)?);
    }
    if dvd {
        Ok(DataTrack {
            first: 0,
            continuations: Vec::new(),
            count: header.geometry.units,
            toc: crate::DiscToc::single(header.geometry.units),
            mode: Mode::Cooked,
            audio: Vec::new(),
        })
    } else {
        data_track(tracks, header.geometry.units)
    }
}
