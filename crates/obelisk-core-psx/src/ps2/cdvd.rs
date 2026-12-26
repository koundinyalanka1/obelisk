use super::{DiscRequest, Medium};

// CDVDMAN error codes (SCECdvdErrorCode). The error port is read-to-clear.
const UNSUPPORTED_COMMAND: u8 = 0x10;
const NO_DISC: u8 = 0x12;
const INVALID_LENGTH: u8 = 0x21;
const INVALID_PARAMETER: u8 = 0x22;

use obelisk_media::SINGLE_LAYER_DVD_MAX_SECTORS;

// Nominal peak transfer rates. Model one sector of latency even on the
// first read, without trying to predict seek time or spindle position.
const IOP_HZ: u64 = super::EE_HZ / 8;
const CD_TICKS: u32 = (IOP_HZ / (24 * 75)) as u32;
const DVD_TICKS: u32 = (IOP_HZ * 2048).div_ceil(4 * 1_385_000) as u32;

fn bcd(n: u32) -> u8 {
    (((n / 10) % 10) * 16 + (n % 10)) as u8
}

pub(super) struct Cdvd {
    pub kind: u8,
    serial_letters: [u8; 4],
    serial_number: u32,
    leadout: u32,
    layer_break: Option<u32>,
    tracks: [u32; 99],
    track_count: u8,
    cmd: u8,
    params: [u8; 16],
    count: usize,
    reply: [u8; 16],
    pos: usize,
    len: usize,
    lba: u32,
    left: u32,
    cd_size: usize,
    delay: u32,
    data: [u8; 2352],
    cursor: usize,
    valid: usize,
    pub irq: u8,
    error: u8,
    key: [u8; 16],
    key_xor: u8,
    dec_set: u8,
    // Frontend diagnostic only. A guest can read and clear the error before
    // the end of the field. Keep the first unsupported request until eject.
    unsupported: Option<u8>,
    reported: bool,
    clock: u64,
    config: [u8; 256],
    writable: bool,
    block: usize,
    end: usize,
    area: [u8; 8],
    sticky: u8,
    scmd: u8,
    sparams: [u8; 16],
    scount: usize,
}
emu_common::state_fields!(Cdvd,kind,serial_letters,serial_number,leadout,tracks,track_count,
    cmd,params,count,reply,pos,len,lba,left,cd_size,delay,data,cursor,valid,irq,error,
    key,key_xor,dec_set,
    clock,config,writable,block,end,area,sticky,scmd,sparams,scount;
    |c| matches!(c.kind,0 | 0x12 | 0x14) && c.track_count<=99 && c.serial_number<100_000
        && c.count<=16 && c.scount<=16
        && matches!(c.cd_size,2048|2328|2340) && c.pos<=c.len && c.len<=16 && c.cursor<=c.valid
        && matches!(c.valid,0|1024|2048|2064|2328|2340|2352) && c.cursor.is_multiple_of(4)
        && c.block<=c.end && c.end<=13);
impl Cdvd {
    pub fn new(medium: impl Into<Medium>) -> Self {
        let medium = medium.into();
        Self {
            kind: medium.kind,
            serial_letters: medium.serial_letters,
            serial_number: medium.serial_number,
            leadout: medium.leadout,
            layer_break: medium.layer_break,
            tracks: medium.tracks,
            track_count: medium.track_count,
            cmd: 0,
            params: [0; 16],
            count: 0,
            reply: [0; 16],
            pos: 0,
            len: 0,
            lba: 0,
            left: 0,
            cd_size: 2048,
            delay: 0,
            data: [0; 2352],
            cursor: 0,
            valid: 0,
            irq: 0,
            error: 0,
            key: [0; 16],
            key_xor: 0,
            dec_set: 0,
            unsupported: None,
            reported: false,
            clock: 0,
            config: [0; 256],
            writable: false,
            block: 0,
            end: 0,
            area: [0; 8],
            sticky: if medium.kind == 0 { 1 } else { 10 },
            scmd: 0,
            sparams: [0; 16],
            scount: 0,
        }
    }
    pub fn configure(&mut self, settings: super::firmware::Settings) {
        self.config = settings.config;
        self.area = settings.area;
    }
    pub fn reset(&mut self) {
        let medium = Medium {
            kind: self.kind,
            serial_letters: self.serial_letters,
            serial_number: self.serial_number,
            leadout: self.leadout,
            layer_break: self.layer_break,
            tracks: self.tracks,
            track_count: self.track_count,
        };
        *self = Self {
            config: self.config,
            area: self.area,
            clock: self.clock,
            ..Self::new(medium)
        };
    }
    fn status(&self) -> u8 {
        if self.kind == 0 {
            1
        } else if self.left != 0 {
            6
        } else {
            10
        }
    }
    pub fn mount(&mut self, medium: Medium) {
        self.kind = medium.kind;
        self.serial_letters = medium.serial_letters;
        self.serial_number = medium.serial_number;
        self.leadout = medium.leadout;
        self.layer_break = medium.layer_break;
        self.tracks = medium.tracks;
        self.track_count = medium.track_count;
        self.lba = 0;
        self.count = 0;
        self.error = 0;
        self.key = [0; 16];
        self.key_xor = 0;
        self.dec_set = 0;
        self.unsupported = None;
        self.reported = false;
        self.left = 0;
        self.valid = 0;
        self.cursor = 0;
        self.sticky |= self.status();
        self.irq |= 8
    }
    pub fn take_unsupported(&mut self) -> Option<u8> {
        let cmd = self.unsupported?;
        if std::mem::replace(&mut self.reported, true) {
            return None;
        }
        Some(cmd)
    }
    fn sector_ticks(&self) -> u32 {
        if self.kind == 0x14 {
            DVD_TICKS
        } else {
            CD_TICKS
        }
    }
    pub fn ticks_to_read(&self) -> Option<u32> {
        (self.left != 0 && self.valid == 0).then_some(self.delay)
    }
    pub fn advance(&mut self, n: u32) -> Option<DiscRequest> {
        self.clock = self.clock.wrapping_add(n as u64);
        self.delay = self.delay.saturating_sub(n);
        if self.left == 0 || self.valid != 0 || self.delay != 0 {
            return None;
        }
        // Streaming reads can straddle the lead-out. Complete the readable
        // prefix, then deliver a drive error without touching the host file.
        if self.lba >= self.leadout {
            self.supply(&[], false);
            return None;
        }
        Some(
            if matches!(self.cmd, 7 | 14) || self.cmd == 6 && self.cd_size != 2048 {
                DiscRequest::Cd2352(self.lba)
            } else {
                DiscRequest::User2048(self.lba)
            },
        )
    }
    pub fn supply(&mut self, data: &[u8], ok: bool) {
        if !ok {
            self.error = 0x30;
            self.irq |= 2;
            self.left = 0;
            return;
        }
        // Read ahead while DMA drains this sector. A stalled consumer
        // still owns the buffer and can never be overwritten by advance().
        self.delay = self.sector_ticks();
        self.cursor = 0;
        if self.cmd == 6 && data.len() == 2352 {
            // CD data modes retain either the MSF header or just the
            // payload and trailer. CDDA below keeps the whole raw sector.
            self.valid = self.cd_size;
            self.data[..self.valid].copy_from_slice(&data[2352 - self.valid..]);
        } else if self.cmd == 8 && data.len() == 2048 {
            // The frontend supplies DVD user data. The IOP sees a sector
            // identifier, eight reserved bytes, payload and four EDC bytes.
            self.data[..2064].fill(0);
            let id = 0x20000000 | (self.lba.wrapping_add(0x30000) & 0xffffff);
            self.data[..4].copy_from_slice(&id.to_be_bytes());
            self.data[12..2060].copy_from_slice(data);
            self.valid = 2064;
        } else {
            self.valid = data.len();
            self.data[..self.valid].copy_from_slice(data);
        }
    }
    fn unscramble(&self, mut b: u8) -> u8 {
        if self.cmd != 9 && self.dec_set != 0 {
            if self.dec_set & 1 != 0 {
                b ^= self.key[4];
            }
            if self.dec_set & 2 != 0 {
                b = b.rotate_right(u32::from((self.dec_set >> 4) & 7));
            }
        }
        b
    }
    /// DMA has to wait for the next sector.
    pub fn empty(&self) -> bool {
        self.cursor >= self.valid
    }
    pub fn pop(&mut self) -> Option<u32> {
        if self.empty() {
            return None;
        }
        let raw: [u8; 4] = self.data[self.cursor..self.cursor + 4].try_into().unwrap();
        let word = u32::from_le_bytes(raw.map(|b| self.unscramble(b)));
        self.cursor += 4;
        if self.cursor == self.valid {
            if self.cmd != 9 {
                self.lba = self.lba.wrapping_add(1);
            }
            self.left = self.left.saturating_sub(1);
            self.cursor = 0;
            self.valid = 0;
            if self.left == 0 {
                self.irq |= 2
            }
        }
        Some(word)
    }
    /// Complete a single-packet GetTOC transfer even when CDVDMAN requests
    /// only the 1024-byte prefix instead of all 2064 buffered bytes.
    pub fn finish_dma(&mut self) {
        if self.cmd == 9 && self.left != 0 {
            self.left = 0;
            self.valid = 0;
            self.cursor = 0;
            self.irq |= 2;
        }
    }
    fn build_toc(&mut self) {
        self.data[..2064].fill(0);
        if self.kind == 0x14 {
            let dual = self.leadout > SINGLE_LAYER_DVD_MAX_SECTORS;
            let header = if dual {
                [0x24, 0x02, 0xf2, 0x00, 0x41, 0x95]
            } else {
                [0x04, 0x02, 0xf2, 0x00, 0x86, 0x72]
            };
            self.data[..6].copy_from_slice(&header);
            let layout = if dual {
                [0x01, 0x02, 0x21, 0x10, 0x00, 0x03, 0x00, 0x00]
            } else {
                [0x01, 0x02, 0x01, 0x00, 0x00, 0x03, 0x00, 0x00]
            };
            self.data[12..20].copy_from_slice(&layout);
            let layer_sectors = if dual {
                self.layer_break.unwrap_or_else(|| {
                    emu_common::probe::gap("DVD-layer-break", 0);
                    self.leadout / 2
                })
            } else {
                self.leadout
            };
            let end_psn = layer_sectors.max(1).saturating_sub(1).wrapping_add(0x30000);
            self.data[20..24].copy_from_slice(&end_psn.to_be_bytes());
        } else {
            let count = usize::from(self.track_count).clamp(1, 99);
            let [lm, ls, lf] = crate::devices::cdrom::msf(self.leadout.saturating_add(150));
            self.data[..10].copy_from_slice(&[0x41, 0x00, 0xa0, 0, 0, 0, 0, 0x01, 0x20, 0x00]);
            self.data[10..20].copy_from_slice(&[
                0x01,
                0x00,
                0xa1,
                0,
                0,
                0,
                0,
                bcd(count as u32),
                0x00,
                0x00,
            ]);
            self.data[20..30].copy_from_slice(&[0x01, 0x00, 0xa2, 0, 0, 0, 0, lm, ls, lf]);
            for i in 0..count {
                let [tm, ts, tf] = crate::devices::cdrom::msf(self.tracks[i].saturating_add(150));
                let ctrl = if i == 0 { 0x41 } else { 0x01 };
                self.data[30 + i * 10..40 + i * 10].copy_from_slice(&[
                    ctrl,
                    0x00,
                    bcd(i as u32 + 1),
                    0,
                    0,
                    0,
                    0,
                    tm,
                    ts,
                    tf,
                ]);
            }
        }
        self.cursor = 0;
        self.valid = 2064;
        self.left = 1;
        self.delay = 0;
        self.sticky |= 6;
    }
    fn load_key(&mut self, arg2: u32) {
        self.key.fill(0);
        self.key_xor = 0;
        let letters = if self.serial_letters != [0; 4] {
            (u32::from(self.serial_letters[3] & 0x7f))
                | (u32::from(self.serial_letters[2] & 0x7f) << 7)
                | (u32::from(self.serial_letters[1] & 0x7f) << 14)
                | (u32::from(self.serial_letters[0] & 0x7f) << 21)
        } else {
            0
        };
        let numbers = self.serial_number;
        let key_0_3 = ((numbers & 0x1fc00) >> 10) | ((letters & 0x01ff_ffff) << 7);
        let key_4 = (((numbers & 0x0001f) << 3) | ((letters & 0x0e00_0000) >> 25)) as u8;
        let key_14 = (((numbers & 0x003e0) >> 2) | 0x04) as u8;
        match arg2 {
            75 => {
                self.key[..4].copy_from_slice(&key_0_3.to_le_bytes());
                self.key[4] = key_4;
                self.key[14] = key_14;
                self.key[15] = 0x05;
            }
            4246 => {
                self.key[..5].copy_from_slice(&[0x07, 0xf7, 0xf2, 0x01, 0x00]);
                self.key[15] = 0x01;
            }
            _ => {
                self.key[..4].copy_from_slice(&key_0_3.to_le_bytes());
                self.key[4] = key_4;
                self.key[15] = 0x01;
            }
        }
    }
    pub fn read(&mut self, r: u32) -> u8 {
        match r {
            4 => self.cmd,
            5 => {
                if self.left == 0 {
                    0x4e | u8::from(self.error != 0)
                } else {
                    0x80
                }
            }
            6 => std::mem::take(&mut self.error),
            8 => self.irq,
            10 => self.status(),
            11 => self.sticky | self.status(),
            12..=14 => crate::devices::cdrom::msf(self.lba.saturating_add(150))[(r - 12) as usize],
            15 => self.kind,
            22 => self.scmd,
            23 => {
                if self.pos == self.len {
                    0x40
                } else {
                    0
                }
            }
            24 if self.pos < self.len => {
                self.pos += 1;
                self.reply[self.pos - 1]
            }
            0x20..=0x24 => self.key[(r - 0x20) as usize],
            0x28..=0x2c => self.key[(r - 0x23) as usize],
            0x30..=0x34 => self.key[(r - 0x26) as usize],
            0x38 => self.key[15],
            0x39 => self.key_xor,
            0x3a => self.dec_set,
            24 => 0, // reply FIFO empty
            _ => {
                emu_common::probe::register(0x1f402000 | r, false);
                0
            }
        }
    }
    pub fn write(&mut self, r: u32, v: u8) {
        match r {
            23 if self.scount < 16 => {
                self.sparams[self.scount] = v;
                self.scount += 1;
            }
            5 if self.count < 16 => {
                self.params[self.count] = v;
                self.count += 1
            }
            4 => {
                if super::debug_env("OBELISK_PS2_TRACE") {
                    eprintln!(
                        "CDVD NCMD {:#04x} params={:02x?}",
                        v,
                        &self.params[..self.count]
                    );
                    super::iop_bus::DEBUG_NCMD.store(true, std::sync::atomic::Ordering::Relaxed);
                }
                self.cmd = v;
                self.left = 0;
                self.valid = 0;
                self.cursor = 0;
                self.error = 0;
                let sector = u32::from_le_bytes(self.params[..4].try_into().unwrap());
                match v {
                    0 | 1 | 4 => (), // NOP, reset command latch, pause
                    2 | 3 => self.lba = 0,
                    5..=9 | 12 | 14 if self.kind == 0 => {
                        if v == 12 {
                            self.key.fill(0);
                            self.key_xor = 0;
                        }
                        self.error = NO_DISC;
                    }
                    5 if self.count >= 4 => self.lba = sector,
                    5 => self.error = INVALID_PARAMETER,
                    6..=8 | 14 if self.count < 8 => self.error = INVALID_PARAMETER,
                    6..=8 | 14 if self.params[4..8] == [0; 4] => self.error = INVALID_LENGTH,
                    6..=8 | 14 => {
                        self.lba = sector;
                        self.left = u32::from_le_bytes(self.params[4..8].try_into().unwrap());
                        self.cd_size = match self.params[..self.count].get(10) {
                            Some(1) => 2328,
                            Some(2) => 2340,
                            _ => 2048,
                        };
                        self.sticky |= 6;
                        self.delay = self.sector_ticks();
                    }
                    9 => self.build_toc(),
                    12 if self.count < 7 => {
                        self.key.fill(0);
                        self.key_xor = 0;
                        self.error = INVALID_PARAMETER;
                    }
                    12 => {
                        let arg2 = u32::from_le_bytes(self.params[3..7].try_into().unwrap());
                        self.load_key(arg2);
                    }
                    _ => {
                        emu_common::probe::gap("CDVD-NCMD", u32::from(v));
                        self.unsupported.get_or_insert(v);
                        self.error = UNSUPPORTED_COMMAND;
                    }
                }
                if self.left == 0 {
                    self.irq |= 2
                }
                self.count = 0
            }
            7 => {
                if super::debug_env("OBELISK_PS2_TRACE") {
                    eprintln!(
                        "CDVD BREAK pc={:#x} cmd={:#x} lba={:#x} remaining={} cursor={} valid={} t={}",
                        super::iop_bus::DEBUG_IOP_PC.load(std::sync::atomic::Ordering::Relaxed),
                        self.cmd,
                        self.lba,
                        self.left,
                        self.cursor,
                        self.valid,
                        self.clock
                    );
                }
                self.left = 0;
                self.valid = 0;
                self.cursor = 0;
                self.irq |= 2
            }
            8 => self.irq &= !v,
            0x3a => self.dec_set = v,
            22 => {
                if super::debug_env("OBELISK_PS2_TRACE") {
                    eprintln!(
                        "CDVD SCMD {:#04x} sparams={:02x?}",
                        v,
                        &self.sparams[..self.scount]
                    );
                }
                self.scmd = v;
                self.pos = 0;
                self.reply.fill(0);
                self.len = match v {
                    2 => {
                        let [m, s, f] = crate::devices::cdrom::msf(self.lba.saturating_add(150));
                        self.reply[..11].copy_from_slice(&[0, 0x41, 1, 1, 0, 0, 0, 0, m, s, f]);
                        11
                    }
                    3 => {
                        self.reply[..4].copy_from_slice(&[3, 6, 2, 0]);
                        4
                    }
                    5 => {
                        self.sticky = self.status();
                        1
                    }
                    8 => {
                        let seconds = self.clock / IOP_HZ;
                        let bcd = |n: u64| ((n / 10) * 16 + n % 10) as u8;
                        let mut days = (seconds / 86400) % 36525;
                        let mut year = 4;
                        while days >= if year % 4 == 0 { 366 } else { 365 } {
                            days -= if year % 4 == 0 { 366 } else { 365 };
                            year += 1
                        }
                        let mut month = 1;
                        for n in [
                            31,
                            if year % 4 == 0 { 29 } else { 28 },
                            31,
                            30,
                            31,
                            30,
                            31,
                            31,
                            30,
                            31,
                            30,
                            31,
                        ] {
                            if days < n {
                                break;
                            }
                            days -= n;
                            month += 1
                        }
                        self.reply[..8].copy_from_slice(&[
                            0,
                            bcd(seconds % 60),
                            bcd(seconds / 60 % 60),
                            bcd(seconds / 3600 % 24),
                            0,
                            bcd(days + 1),
                            bcd(month),
                            bcd(year % 100),
                        ]);
                        8
                    }
                    0x12 => {
                        self.reply[..9]
                            .copy_from_slice(&[0, 0x00, 0xac, 0xff, 0xff, 0xff, 0xff, 0xb9, 0x86]);
                        9
                    }
                    0x15 => {
                        self.reply[0] = 5;
                        1
                    }
                    0x16 => 1,
                    0x17 => {
                        self.reply[1..9].copy_from_slice(b"SCPH-390");
                        9
                    }
                    0x1a => {
                        self.reply[0] = 1;
                        1
                    }
                    0x1e => 5, // no remote control button pressed
                    0x20 => 3,
                    0x22 => 10,
                    0x36 => {
                        self.reply[1..9].copy_from_slice(&self.area);
                        15
                    }
                    0x40 => {
                        let (start, max) = match self.sparams[1] {
                            0 => (0, 4),
                            1 => (4, 2),
                            2 => (6, 7),
                            _ => (0, 0),
                        };
                        self.writable = self.sparams[0] == 1;
                        self.block = start;
                        self.end = if self.scount == 3 && self.sparams[0] <= 1 {
                            start + max.min(self.sparams[2] as usize)
                        } else {
                            start
                        };
                        self.reply[0] = u8::from(self.end == self.block);
                        1
                    }
                    0x41 => {
                        if !self.writable && self.block < self.end {
                            self.reply
                                .copy_from_slice(&self.config[self.block * 16..][..16]);
                            self.block += 1;
                        }
                        16
                    }
                    0x42 => {
                        if self.writable && self.block < self.end && self.scount == 16 {
                            self.config[self.block * 16..][..16].copy_from_slice(&self.sparams);
                            self.block += 1;
                        } else {
                            self.reply[0] = 1;
                        }
                        1
                    }
                    0x43 => {
                        self.writable = false;
                        self.end = 0;
                        self.block = 0;
                        1
                    }
                    _ => {
                        emu_common::probe::gap("CDVD-SCMD", u32::from(v));
                        1
                    }
                };
                self.scount = 0;
            }
            _ => emu_common::probe::register(0x1f402000 | r, true),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use emu_common::state::{State, Stream};

    #[test]
    fn dual_layer_toc_follows_the_disc_across_reset_and_tray_changes() {
        let mut drive = Cdvd::new(Medium {
            kind: 0x14,
            leadout: 4_000_000,
            layer_break: Some(2_150_400),
            ..Medium::EMPTY
        });
        drive.reset();
        drive.build_toc();
        assert_eq!(
            drive.data[20..24],
            (0x30000u32 + 2_150_400 - 1).to_be_bytes()
        );
        drive.mount(test_medium(0x14));
        drive.build_toc();
        assert_eq!(drive.data[20..24], (0x30000u32 + 200_000 - 1).to_be_bytes());
        assert_eq!(drive.layer_break, None);
    }

    fn test_medium(kind: u8) -> Medium {
        Medium {
            kind,
            leadout: if kind == 0 { 0 } else { 200_000 },
            track_count: u8::from(kind != 0),
            ..Medium::EMPTY
        }
    }

    fn subcommand(c: &mut Cdvd, cmd: u8, params: &[u8]) -> Vec<u8> {
        for &p in params {
            c.write(23, p)
        }
        c.write(22, cmd);
        let mut out = Vec::new();
        while c.read(23) & 64 == 0 {
            assert!(out.len() < 16);
            out.push(c.read(24));
        }
        out
    }

    #[test]
    fn rejected_commands_complete_with_a_latched_error_and_no_dma() {
        let mut drive = Cdvd::new(test_medium(0x14));
        for (cmd, params, error) in [
            (0xfe, 7, UNSUPPORTED_COMMAND),
            (5, 3, INVALID_PARAMETER),
            (8, 7, INVALID_PARAMETER),
            (8, 11, INVALID_LENGTH),
            (12, 6, INVALID_PARAMETER),
        ] {
            for _ in 0..params {
                drive.write(5, 0);
            }
            drive.write(4, cmd);
            assert_eq!(drive.read(8), 2);
            assert_eq!(drive.read(5) & 0xc1, 0x41);
            drive.write(8, 2);
            assert_eq!(drive.read(6), error);
            assert_eq!(drive.read(6), 0);
            assert_eq!(drive.read(5) & 0xc1, 0x40);
            assert!(drive.advance(10_000).is_none());
            assert_eq!(drive.pop(), None);
        }
        assert_eq!(drive.take_unsupported(), Some(0xfe));
        drive.write(4, 0xfe);
        assert_eq!(drive.take_unsupported(), None);
        drive.mount(Medium::EMPTY);
        drive.write(4, 8);
        assert_eq!(drive.read(6), NO_DISC);
        drive.mount(test_medium(0x14));
        drive.write(4, 0xfd);
        assert_eq!(drive.take_unsupported(), Some(0xfd));
        for byte in [16, 0, 0, 0, 1, 0, 0, 0] {
            drive.write(5, byte);
        }
        drive.write(4, 8);
        assert_eq!(drive.read(6), 0);
        assert!(matches!(
            drive.advance(DVD_TICKS),
            Some(DiscRequest::User2048(16))
        ));
    }

    #[test]
    fn streaming_past_leadout_completes_the_readable_prefix_then_interrupts() {
        let mut drive = Cdvd::new(test_medium(0x14));
        for byte in (drive.leadout - 1)
            .to_le_bytes()
            .into_iter()
            .chain(2u32.to_le_bytes())
        {
            drive.write(5, byte);
        }
        drive.write(4, 6);
        assert!(matches!(
            drive.advance(DVD_TICKS),
            Some(DiscRequest::User2048(199_999))
        ));
        drive.supply(&[0; 2048], true);
        for _ in 0..512 {
            assert_eq!(drive.pop(), Some(0));
        }
        assert_eq!(drive.read(8), 0);
        assert!(drive.advance(DVD_TICKS).is_none());
        assert_eq!(drive.read(8), 2);
        assert_eq!(drive.read(6), 0x30);
        assert_eq!(drive.ticks_to_read(), None);
        assert_eq!(drive.pop(), None);
    }

    #[test]
    fn sector_cadence_tracks_the_medium_and_overlaps_dma() {
        for (kind, cmd, ticks) in [
            (0x12, 6, 20_480),
            (0x12, 7, 20_480),
            (0x12, 14, 20_480),
            (0x14, 6, 13_628),
            (0x14, 8, 13_628),
        ] {
            let mut drive = Cdvd::new(test_medium(kind));
            for p in [16, 0, 0, 0, 3, 0, 0, 0] {
                drive.write(5, p);
            }
            drive.write(4, cmd);
            assert_eq!(drive.ticks_to_read(), Some(ticks));
            assert!(drive.advance(ticks - 1).is_none());
            assert!(drive.advance(1).is_some());
            let raw = [0; 2352];
            let data = if matches!(cmd, 7 | 14) {
                &raw[..]
            } else {
                &raw[..2048]
            };
            drive.supply(data, true);
            assert!(drive.advance(512).is_none());
            while drive.pop().is_some() {}
            assert_eq!(drive.ticks_to_read(), Some(ticks - 512));
            assert!(drive.advance(ticks - 513).is_none());
            assert!(drive.advance(1).is_some());
            drive.supply(data, true);
            // Even an overdue read cannot replace an undrained sector.
            assert!(drive.advance(2 * ticks).is_none());
            assert_eq!(drive.ticks_to_read(), None);
            assert!(drive.pop().is_some());
            while drive.pop().is_some() {}
            assert_eq!(drive.ticks_to_read(), Some(0));
            assert!(drive.advance(0).is_some());
        }
    }

    #[test]
    fn dvd_dma_resumes_after_restore_and_stops_on_eject() {
        let mut c = Cdvd::new(test_medium(0x14));
        for p in 16u32.to_le_bytes() {
            c.write(5, p);
        }
        assert_eq!(subcommand(&mut c, 0x40, &[0, 1, 2]), [0]);
        for p in 2u32.to_le_bytes() {
            c.write(5, p);
        }
        c.write(4, 8);
        assert_eq!(c.read(5), 0x80);
        assert!(c.advance(DVD_TICKS - 1).is_none());
        assert!(matches!(c.advance(1), Some(DiscRequest::User2048(16))));
        c.supply(&[0xa5; 2048], true);
        assert_eq!(c.pop().unwrap().to_le_bytes(), [0x20, 3, 0, 16]);
        assert_eq!((c.pop(), c.pop()), (Some(0), Some(0)));
        let mut state = [0; 4096];
        c.state(&mut Stream::Write(&mut state)).unwrap();
        let mut restored = Cdvd::new(Medium::EMPTY);
        restored.state(&mut Stream::Read(&state)).unwrap();
        for d in [&mut c, &mut restored] {
            for _ in 0..512 {
                assert_eq!(d.pop(), Some(0xa5a5a5a5));
            }
            assert_eq!(d.pop(), Some(0));
            assert_eq!(d.pop(), None);
            assert_eq!([12, 13, 14].map(|r| d.read(r)), [0, 2, 0x17]);
            assert_eq!(d.read(8), 0);
            assert!(matches!(
                d.advance(DVD_TICKS),
                Some(DiscRequest::User2048(17))
            ));
            d.supply(&[0; 2048], true);
            d.mount(Medium::EMPTY);
            assert_eq!(d.pop(), None);
            assert_eq!(d.read(8), 8);
            d.write(8, 8);
            assert_eq!(d.read(8), 0);
            assert_ne!(d.read(11) & 6, 0);
            assert_eq!(subcommand(d, 5, &[]), [0]);
            assert_eq!(d.read(11), 1);
        }
    }

    #[test]
    fn read_cd_latches_format_and_completes_on_the_last_dma_word() {
        let raw: [u8; 2352] = core::array::from_fn(|i| i as u8);
        for (mode, offset) in [(1, 24), (2, 12)] {
            let mut c = Cdvd::new(test_medium(0x12));
            for byte in [16, 0, 0, 0, 1, 0, 0, 0, 0, 0, mode] {
                c.write(5, byte);
            }
            c.write(4, 6);
            for _ in 0..11 {
                c.write(5, 0);
            }
            assert!(matches!(c.advance(CD_TICKS), Some(DiscRequest::Cd2352(16))));
            c.supply(&raw, true);
            for &chunk in raw[offset..].as_chunks::<4>().0 {
                assert_eq!(c.read(8), 0);
                assert_eq!(c.pop().unwrap().to_le_bytes(), chunk);
            }
            assert_eq!(c.read(8), 2);
            assert_eq!(c.pop(), None);
            c.write(8, 2);
            c.write(4, 6);
            assert_eq!(c.read(8), 2);
            assert_eq!(c.read(5) & 0xc0, 0x40);
        }
    }

    #[test]
    fn config_access_is_bounded_and_does_not_rewind_the_rtc() {
        let mut c = Cdvd::new(Medium::EMPTY);
        assert_eq!(subcommand(&mut c, 0x40, &[1, 1, 255]), [0]);
        assert_eq!(subcommand(&mut c, 0x42, &[9; 15]), [1]);
        for v in [9, 10] {
            assert_eq!(subcommand(&mut c, 0x42, &[v; 16]), [0]);
        }
        assert_eq!(subcommand(&mut c, 0x42, &[11; 16]), [1]);
        c.advance(36_864_000 * 61);
        c.reset();
        assert_eq!(subcommand(&mut c, 8, &[]), [0, 1, 1, 0, 0, 1, 1, 4]);
        assert_eq!(subcommand(&mut c, 0x40, &[0, 1, 2]), [0]);
        assert_eq!(subcommand(&mut c, 0x42, &[1; 16]), [1]);
        for v in [9, 10] {
            assert_eq!(subcommand(&mut c, 0x41, &[]), [v; 16]);
        }
        assert_eq!(subcommand(&mut c, 0x43, &[]), [0]);
        assert_eq!(subcommand(&mut c, 0x41, &[]), [0; 16]);
    }

    #[test]
    fn read_key_packs_catalog_serial_and_dec_set_unscrambles_dma_reads() {
        let mut c = Cdvd::new(Medium {
            kind: 0x14,
            serial_letters: *b"SCES",
            serial_number: 51844,
            leadout: 300_000,
            track_count: 1,
            ..Medium::EMPTY
        });
        for p in [0, 0, 0, 75, 0, 0, 0] {
            c.write(5, p);
        }
        c.write(4, 0x0c);
        assert_eq!(c.read(8), 2);
        assert_eq!(c.read(6), 0);
        c.write(8, 2);
        assert_eq!(
            [0x20, 0x21, 0x22, 0x23, 0x24, 0x34, 0x38, 0x39].map(|r| c.read(r)),
            [0xb2, 0x69, 0x71, 0x38, 0x25, 0xa4, 0x05, 0x00]
        );

        // Reset preserves the mounted disc's serial while clearing command state.
        c.reset();
        for p in [0, 0, 0, 75, 0, 0, 0] {
            c.write(5, p);
        }
        c.write(4, 0x0c);
        c.write(8, 2);
        assert_eq!(c.read(0x24), 0x25);

        // Scramble a 2048-byte logo sector by left-rotating 3 bits then XORing key[4];
        // DEC_SET = 0x33 (XOR key[4] + right-rotate 3 bits) must recover the original bytes.
        let plain: [u8; 2048] = core::array::from_fn(|i| (i.wrapping_mul(37) ^ 0x5a) as u8);
        let scrambled: [u8; 2048] = plain.map(|b| b.rotate_left(3) ^ 0x25);
        c.write(0x3a, 0x33);
        assert_eq!(c.read(0x3a), 0x33);
        for p in [0, 0, 0, 0, 1, 0, 0, 0] {
            c.write(5, p);
        }
        c.write(4, 6);
        assert!(matches!(
            c.advance(DVD_TICKS),
            Some(DiscRequest::User2048(0))
        ));
        c.supply(&scrambled, true);
        let mut recovered = [0u8; 2048];
        for dst in recovered.as_chunks_mut::<4>().0 {
            *dst = c.pop().unwrap().to_le_bytes();
        }
        assert_eq!(recovered, plain);
        assert_eq!(c.read(8), 2);
        c.write(8, 2);
        c.write(0x3a, 0);

        // Special arg2 = 4246 override and boot-certification subcommands.
        for p in [0, 0, 0, 0x96, 0x10, 0, 0] {
            c.write(5, p);
        }
        c.write(4, 0x0c);
        assert_eq!(
            [0x20, 0x21, 0x22, 0x23, 0x24, 0x38].map(|r| c.read(r)),
            [0x07, 0xf7, 0xf2, 0x01, 0x00, 0x01]
        );
        assert_eq!(subcommand(&mut c, 0x15, &[]), [5]);
        assert_eq!(subcommand(&mut c, 0x1a, &[]), [1]);
        assert_eq!(subcommand(&mut c, 0x12, &[]).len(), 9);
    }

    #[test]
    fn get_toc_formats_dvd_and_cd_and_completes_on_partial_dma() {
        let mut dvd = Cdvd::new(Medium {
            kind: 0x14,
            leadout: 4_000_000, // Dual-layer DVD-9
            track_count: 1,
            ..Medium::EMPTY
        });
        dvd.write(4, 9);
        assert_eq!(dvd.read(5), 0x80);
        assert!(dvd.advance(10_000).is_none());
        let first = dvd.pop().unwrap().to_le_bytes();
        assert_eq!(first, [0x24, 0x02, 0xf2, 0x00]);
        for _ in 1..256 {
            assert!(dvd.pop().is_some());
        }
        // CDVDMAN requesting only 1024 bytes via DMA3 still completes GetTOC cleanly.
        assert_eq!(dvd.read(8), 0);
        dvd.finish_dma();
        assert_eq!(dvd.read(8), 2);
        assert_eq!(dvd.read(5) & 0xc0, 0x40);

        let mut tracks = [0; 99];
        tracks[1] = 225;
        let mut cd = Cdvd::new(Medium {
            kind: 0x12,
            leadout: 450,
            tracks,
            track_count: 2,
            ..Medium::EMPTY
        });
        cd.write(4, 9);
        let mut toc = [0u8; 60];
        for dst in toc.as_chunks_mut::<4>().0 {
            *dst = cd.pop().unwrap().to_le_bytes();
        }
        assert_eq!(&toc[..3], &[0x41, 0x00, 0xa0]);
        assert_eq!(toc[7], 0x01);
        assert_eq!(&toc[10..13], &[0x01, 0x00, 0xa1]);
        assert_eq!(toc[17], 0x02);
        assert_eq!(&toc[20..23], &[0x01, 0x00, 0xa2]);
        assert_eq!(&toc[27..30], &[0x00, 0x08, 0x00]); // 450 + 150 = 600 frames = 00:08:00
    }
}
