//! Mounted track layout, optical head and the controller's two sector buffers.
use super::xa::XaDecoder;
use super::{INT_ACKNOWLEDGE, INT_COMPLETE, INT_ERROR, Response, SECOND_GETID, Scheduled};
use obelisk_media::{CdSector, DiscToc, Region, SectorFormat};

pub(super) const SECTOR_TICKS: u32 = 33_868_800 / 75;

fn bcd(value: u32) -> u8 {
    ((value / 10) << 4 | (value % 10)) as u8
}

fn decimal(value: u8) -> Option<u32> {
    (value & 15 < 10 && value >> 4 < 10)
        .then_some(u32::from(value >> 4) * 10 + u32::from(value & 15))
}

pub(crate) fn msf(frames: u32) -> [u8; 3] {
    [bcd(frames / 4500), bcd(frames / 75 % 60), bcd(frames % 75)]
}

fn location(p: &[u8]) -> Option<u32> {
    let (m, s, f) = (decimal(p[0])?, decimal(p[1])?, decimal(p[2])?);
    (s < 60 && f < 75)
        .then_some(m * 4500 + s * 75 + f)?
        .checked_sub(150)
}

pub(crate) struct Mounted {
    toc: DiscToc,
    region: Option<Region>,
    target: Option<u32>,
    next: u32,
    last: Option<u32>,
    motor: bool,
    reading: bool,
    playing: bool,
    muted: bool,
    xa: XaDecoder,
    audio: CdSector,
    audio_pos: usize,
    ticks: u32,
    filter: [u8; 2],
    header: Option<[u8; 8]>,
    sector: CdSector,
    length: usize,
    fifo: CdSector,
    pos: usize,
    end: usize,
}

impl Mounted {
    pub(crate) fn new(toc: DiscToc, region: Option<Region>) -> Self {
        Self {
            toc,
            region,
            target: None,
            next: 0,
            last: None,
            motor: true,
            reading: false,
            playing: false,
            muted: false,
            xa: XaDecoder::new(),
            audio: [0; 2352],
            audio_pos: 2352,
            ticks: 0,
            filter: [0; 2],
            header: None,
            sector: [0; 2352],
            length: 0,
            fifo: [0; 2352],
            pos: 0,
            end: 0,
        }
    }

    pub(super) fn reset(&mut self) {
        self.target = None;
        self.next = 0;
        self.last = None;
        self.header = None;
        self.motor = true;
        self.reading = false;
        self.playing = false;
        self.muted = false;
        self.audio_pos = 2352;
        self.ticks = 0;
        self.filter = [0; 2];
        self.xa.clear();
        self.length = 0;
        self.pos = 0;
        self.end = 0;
    }

    pub(super) fn stat(&self) -> u8 {
        (u8::from(self.motor) << 1) | (u8::from(self.reading) << 5) | (u8::from(self.playing) << 7)
    }
    pub(super) fn streaming(&self) -> bool {
        self.reading || self.playing
    }
    pub(super) fn ticks_to_sector(&self) -> u32 {
        if self.streaming() {
            self.ticks.max(1)
        } else {
            u32::MAX
        }
    }
    pub(super) fn playing(&self) -> bool {
        self.playing
    }
    pub(super) fn advance(&mut self, ticks: u32) {
        self.ticks = self.ticks.saturating_sub(ticks);
    }
    pub(super) fn due(&self) -> bool {
        self.streaming() && self.ticks == 0
    }
    pub(super) fn next_lba(&self) -> u32 {
        self.next
    }

    pub(super) fn audio_sample(&mut self, double: bool, xa_mute: bool) -> [i16; 2] {
        if !self.playing {
            let frame = self.xa.sample();
            return if self.muted || xa_mute { [0; 2] } else { frame };
        }
        if self.audio_pos >= self.audio.len() {
            return [0; 2];
        }
        let [a, b, c, d] = self.audio[self.audio_pos..self.audio_pos + 4]
            .try_into()
            .unwrap();
        self.audio_pos += if double { 8 } else { 4 };
        if self.muted {
            [0; 2]
        } else {
            [i16::from_le_bytes([a, b]), i16::from_le_bytes([c, d])]
        }
    }

    pub(super) fn end_audio(&mut self, mode: u8) -> Option<Response> {
        if !self.playing || self.ticks != 0 {
            return None;
        }
        let leadout = self.next >= self.toc.leadout();
        let change = self
            .last
            .is_some_and(|last| self.toc.position(last).0 != self.toc.position(self.next).0);
        if !(leadout || mode & 2 != 0 && change) {
            return None;
        }
        self.playing = false;
        self.motor = !leadout;
        self.audio_pos = self.audio.len();
        Some(Response::new(4, &[self.stat()]))
    }

    pub(super) fn accept_audio(
        &mut self,
        data: &CdSector,
        kind: Option<SectorFormat>,
        mode: u8,
    ) -> Option<Response> {
        self.update_header(data, kind);
        match kind {
            Some(SectorFormat::Audio) => self.audio.copy_from_slice(data),
            Some(_) => self.audio.fill(0), // Play on a data track is muted by the drive.
            None => {
                self.playing = false;
                return Some(Response::new(INT_ERROR, &[self.stat() | 1, 4]));
            }
        }
        self.audio_pos = 0;
        let lba = self.next;
        self.last = Some(lba);
        self.next += 1;
        self.ticks = SECTOR_TICKS >> (mode >> 7);
        let absolute = msf(lba + 150);
        if mode & 4 == 0 || absolute[2] & 15 != 0 {
            return None;
        }
        let (track, index, relative) = self.toc.position(lba);
        let time = if absolute[2] & 0x10 != 0 {
            let [m, s, f] = msf(relative);
            [m, s | 0x80, f]
        } else {
            absolute
        };
        let channel = (lba & 1) as usize;
        let peak = self
            .audio
            .as_chunks::<4>()
            .0
            .iter()
            .map(|sample| {
                let i = 2 * channel;
                i16::from_le_bytes([sample[i], sample[i + 1]]).unsigned_abs()
            })
            .max()
            .unwrap_or(0)
            .min(0x7fff)
            | ((channel as u16) << 15);
        let [lo, hi] = peak.to_le_bytes();
        Some(Response::new(
            1,
            &[
                self.stat(),
                bcd(track as u32 + 1),
                index,
                time[0],
                time[1],
                time[2],
                lo,
                hi,
            ],
        ))
    }

    pub(super) fn request(&mut self, enable: bool) {
        if !enable {
            self.pos = 0;
            self.end = 0;
        } else if self.pos == self.end {
            self.fifo[..self.length].copy_from_slice(&self.sector[..self.length]);
            self.pos = 0;
            self.end = self.length;
        }
    }
    pub(super) fn available(&self) -> usize {
        self.end - self.pos
    }
    pub(super) fn drain_words(&mut self, limit: u32, mut put: impl FnMut([u8; 4]) -> bool) -> u32 {
        let count = limit.min((self.available() / 4) as u32);
        for n in 0..count {
            if !put(self.fifo[self.pos..self.pos + 4].try_into().unwrap()) {
                return n;
            }
            self.pos += 4;
        }
        count
    }

    pub(super) fn fifo_loaded(&self) -> bool {
        self.end != 0
    }
    pub(super) fn pop(&mut self) -> Option<u8> {
        if self.pos == self.end {
            // RDDATA repeats a sector-size-dependent byte after the payload.
            // DRQSTS still goes low when the final real byte is consumed.
            return match self.end {
                2048 => Some(self.fifo[2048 - 8]),
                2340 => Some(self.fifo[2340 - 4]),
                _ => None,
            };
        }
        let byte = self.fifo[self.pos];
        self.pos += 1;
        Some(byte)
    }

    pub(super) fn accept(
        &mut self,
        data: &CdSector,
        kind: Option<SectorFormat>,
        mode: u8,
    ) -> Option<Response> {
        let realtime_audio = kind == Some(SectorFormat::Mode2) && data[18] & 0x44 == 0x44;
        if realtime_audio && mode & 0x48 != 0 {
            if mode & 0x40 != 0 && (mode & 8 == 0 || data[16..18] == self.filter) {
                self.xa.decode(data);
            }
            self.advance_sector(data, kind, mode);
            return None;
        }
        let range = match (kind, mode & 0x20 != 0) {
            (Some(SectorFormat::Mode1 | SectorFormat::Mode2), true) => 12..2352,
            (Some(SectorFormat::Mode1), false) => 16..2064,
            (Some(SectorFormat::Mode2), false) => 24..2072,
            (Some(SectorFormat::Cooked), false) => 0..2048,
            _ => {
                self.reading = false;
                self.header = None;
                self.length = 0;
                return Some(Response::new(INT_ERROR, &[self.stat() | 1, 4]));
            }
        };
        self.advance_sector(data, kind, mode);
        self.length = range.len();
        self.sector[..self.length].copy_from_slice(&data[range]);
        Some(Response::new(1, &[self.stat()]))
    }

    fn advance_sector(&mut self, data: &CdSector, kind: Option<SectorFormat>, mode: u8) {
        self.last = Some(self.next);
        self.update_header(data, kind);
        self.next += 1;
        self.ticks = SECTOR_TICKS >> (mode >> 7);
    }

    fn update_header(&mut self, data: &CdSector, kind: Option<SectorFormat>) {
        self.header = match kind {
            Some(SectorFormat::Cooked) => {
                let [m, s, f] = msf(self.next + 150);
                Some([m, s, f, 1, data[0], data[1], data[2], data[3]])
            }
            Some(SectorFormat::Mode1 | SectorFormat::Mode2) => {
                Some(data[12..20].try_into().unwrap())
            }
            _ => None,
        };
    }

    pub(super) fn command(
        &mut self,
        op: u8,
        p: &[u8],
        mode: u8,
    ) -> Option<(Response, Option<Scheduled>)> {
        let stat = self.stat();
        let ack = Response::new(INT_ACKNOWLEDGE, &[stat]);
        let invalid = || Some((Response::new(INT_ERROR, &[stat | 1, 0x10]), None));
        let complete = |stat, ticks| {
            Some(Scheduled {
                ticks,
                response: Response::new(INT_COMPLETE, &[stat]),
            })
        };
        let result = match (op, p) {
            (0x02, [_, _, _]) => {
                let Some(lba) = location(p) else {
                    return invalid();
                };
                if lba >= self.toc.leadout() {
                    return invalid();
                }
                self.target = Some(lba);
                (ack, None)
            }
            (0x03, [] | [_]) => {
                if let Some(&track) = p.first().filter(|&&n| n != 0) {
                    let Some(track) = decimal(track) else {
                        return invalid();
                    };
                    let current = self.toc.position(self.next).0;
                    self.next = self
                        .toc
                        .starts()
                        .get(track as usize - 1)
                        .copied()
                        .unwrap_or(self.toc.starts()[current]);
                    self.target = None;
                } else if let Some(target) = self.target.take() {
                    self.next = target;
                }
                self.xa.clear();
                self.motor = true;
                self.reading = false;
                self.playing = true;
                self.last = None;
                self.header = None;
                self.audio_pos = self.audio.len();
                self.ticks = SECTOR_TICKS >> (mode >> 7);
                (ack, None)
            }
            (0x06 | 0x1b, []) => {
                self.xa.clear();
                if let Some(target) = self.target.take() {
                    self.next = target;
                }
                self.motor = true;
                self.header = None;
                self.reading = true;
                self.playing = false;
                self.ticks = SECTOR_TICKS >> (mode >> 7);
                (ack, None)
            }
            (0x07, []) if self.motor => (Response::new(INT_ERROR, &[stat | 1, 0x20]), None),
            (0x07..=0x09, []) => {
                self.xa.clear();
                // Completion delays in system clocks (psx-spx PAL PSone
                // measurements). Software may poll DMA between INT3 and INT2.
                let double = mode & 0x80 != 0;
                let ticks = match op {
                    0x09 if !self.streaming() => 0x1df2,
                    0x09 if double => 0x10bd93,
                    0x09 => 0x21181c,
                    0x08 if !self.motor => 0x1d7b,
                    0x08 if double => 0x18a6076,
                    0x08 => 0xd38aca,
                    _ => SECTOR_TICKS,
                };
                let first = if op == 8 {
                    Response::new(INT_ACKNOWLEDGE, &[stat & !0x20])
                } else {
                    ack
                };
                if op == 8 {
                    self.target = None;
                    self.next = 0;
                    self.last = None;
                    self.header = None;
                }
                self.motor = op != 8;
                self.reading = false;
                self.playing = false;
                (first, complete(self.stat(), ticks))
            }
            (0x0b | 0x0c, []) => {
                self.muted = op == 0x0b;
                (ack, None)
            }
            (0x0d, [file, channel]) => {
                self.filter = [*file, *channel];
                (ack, None)
            }
            (0x0f, []) => (
                Response::new(
                    INT_ACKNOWLEDGE,
                    &[stat, mode, 0, self.filter[0], self.filter[1]],
                ),
                None,
            ),
            (0x10, []) => match self.header {
                Some(header) => (Response::new(INT_ACKNOWLEDGE, &header), None),
                None => (Response::new(INT_ERROR, &[stat | 1, 0x80]), None),
            },
            (0x11, []) => {
                let lba = self.last.unwrap_or(self.next);
                let (track, index, relative) = self.toc.position(lba);
                let [m, s, f] = msf(relative);
                let [am, as_, af] = msf(lba + 150);
                (
                    Response::new(
                        INT_ACKNOWLEDGE,
                        &[bcd(track as u32 + 1), index, m, s, f, am, as_, af],
                    ),
                    None,
                )
            }
            (0x13, []) => (
                Response::new(
                    INT_ACKNOWLEDGE,
                    &[stat, 1, bcd(self.toc.starts().len() as u32)],
                ),
                None,
            ),
            (0x14, [track]) => {
                let Some(num) = decimal(*track) else {
                    return invalid();
                };
                let lba = if num == 0 {
                    self.toc.leadout()
                } else if let Some(&n) = self.toc.starts().get(num as usize - 1) {
                    n
                } else {
                    return invalid();
                };
                let [m, s, _] = msf(lba + 150);
                (Response::new(INT_ACKNOWLEDGE, &[stat, m, s]), None)
            }
            (0x15 | 0x16, []) => {
                self.xa.clear();
                if let Some(target) = self.target.take() {
                    self.next = target;
                }
                self.last = None;
                self.header = None;
                self.motor = true;
                self.reading = false;
                self.playing = false;
                (ack, complete(self.stat(), SECTOR_TICKS))
            }
            (0x1a, []) => {
                let suffix = match self.region {
                    Some(Region::Japan) => b"SCEI",
                    Some(Region::NorthAmerica) => b"SCEA",
                    Some(Region::Europe) => b"SCEE",
                    None => &[0; 4],
                };
                let mut id = [self.stat(), 0, 0x20, 0, 0, 0, 0, 0];
                let int = if self.region.is_none() {
                    id[0] |= 8;
                    id[1] = 0x80;
                    INT_ERROR
                } else {
                    INT_COMPLETE
                };
                id[4..].copy_from_slice(suffix);
                (
                    ack,
                    Some(Scheduled {
                        ticks: SECOND_GETID,
                        response: Response::new(int, &id),
                    }),
                )
            }
            (0x1e, []) => (ack, complete(stat, SECTOR_TICKS)),
            _ => return None,
        };
        Some(result)
    }
}

emu_common::state_fields!(
    Mounted,
    target, next, last, motor, reading, playing, muted, xa, audio, audio_pos, ticks, filter,
    header, sector, length, fifo, pos, end;
    |s| s.audio_pos <= 2356 && s.audio_pos.is_multiple_of(4) && s.length <= s.sector.len() && s.pos <= s.end && s.end <= s.fifo.len()
);
