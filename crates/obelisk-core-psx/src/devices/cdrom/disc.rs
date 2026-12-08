//! Mounted track layout, optical head and the controller's two sector buffers.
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

fn msf(frames: u32) -> [u8; 3] {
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
    ticks: u32,
    filter: [u8; 2],
    header: [u8; 8],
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
            ticks: 0,
            filter: [0; 2],
            header: [0; 8],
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
        self.motor = true;
        self.reading = false;
        self.ticks = 0;
        self.filter = [0; 2];
        self.length = 0;
        self.pos = 0;
        self.end = 0;
    }

    pub(super) fn stat(&self) -> u8 {
        (u8::from(self.motor) << 1) | (u8::from(self.reading) << 5)
    }
    pub(super) fn reading(&self) -> bool {
        self.reading
    }
    pub(super) fn advance(&mut self, ticks: u32) {
        self.ticks = self.ticks.saturating_sub(ticks);
    }
    pub(super) fn due(&self) -> bool {
        self.reading && self.ticks == 0
    }
    pub(super) fn next_lba(&self) -> u32 {
        self.next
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
    pub(super) fn pop(&mut self) -> Option<u8> {
        if self.available() == 0 {
            return None;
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
    ) -> Response {
        let range = match (kind, mode & 0x20 != 0) {
            (Some(SectorFormat::Mode1 | SectorFormat::Mode2), true) => 12..2352,
            (Some(SectorFormat::Mode1), false) => 16..2064,
            (Some(SectorFormat::Mode2), false) => 24..2072,
            (Some(SectorFormat::Cooked), false) => 0..2048,
            _ => {
                self.reading = false;
                return Response::new(INT_ERROR, &[self.stat() | 1, 4]);
            }
        };
        self.last = Some(self.next);
        if kind == Some(SectorFormat::Cooked) {
            self.header[..3].copy_from_slice(&msf(self.next + 150));
            self.header[3] = 1;
            self.header[4..].copy_from_slice(&data[..4]);
        } else {
            self.header.copy_from_slice(&data[12..20]);
        }
        self.next += 1;
        self.ticks = SECTOR_TICKS >> (mode >> 7);
        self.length = range.len();
        self.sector[..self.length].copy_from_slice(&data[range]);
        Response::new(1, &[self.stat()])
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
            (0x06 | 0x1b, []) => {
                if let Some(target) = self.target.take() {
                    self.next = target;
                }
                self.motor = true;
                self.reading = true;
                self.ticks = SECTOR_TICKS >> (mode >> 7);
                (ack, None)
            }
            (0x07, []) if self.motor => (Response::new(INT_ERROR, &[stat | 1, 0x20]), None),
            (0x07..=0x09, []) => {
                // Completion delays in system clocks (psx-spx PAL PSone
                // measurements). Software may poll DMA between INT3 and INT2.
                let double = mode & 0x80 != 0;
                let ticks = match op {
                    0x09 if !self.reading => 0x1df2,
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
                }
                self.motor = op != 8;
                self.reading = false;
                (first, complete(self.stat(), ticks))
            }
            (0x0b | 0x0c, []) => (ack, None),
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
            (0x10, []) if self.last.is_some() => {
                (Response::new(INT_ACKNOWLEDGE, &self.header), None)
            }
            (0x10, []) => (Response::new(INT_ERROR, &[stat | 1, 0x80]), None),
            (0x11, []) => {
                let lba = self.last.unwrap_or(self.next);
                let track = self
                    .toc
                    .starts()
                    .partition_point(|&s| s <= lba)
                    .saturating_sub(1);
                let [m, s, f] = msf(lba - self.toc.starts()[track]);
                let [am, as_, af] = msf(lba + 150);
                (
                    Response::new(
                        INT_ACKNOWLEDGE,
                        &[bcd(track as u32 + 1), 1, m, s, f, am, as_, af],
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
                if let Some(target) = self.target.take() {
                    self.next = target;
                }
                self.last = None;
                self.motor = true;
                self.reading = false;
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
