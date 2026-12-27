//! Headless ROM0 bring-up for the reference build. The caller owns all files.
use super::{Machine, firmware};
use crate::{playstation::disks::DiscRegion, ps1::Controller};
use obelisk_media::{Console, Disc, ReadAt, Region};

pub struct Probe<F: ReadAt> {
    guest: Box<Machine>,
    disc: Option<Disc<F>>,
    pub region: Region,
    pub version: u16,
    pub sectors: u64,
    pub audio_frames: u64,
    pub sticks: [u8; 4],
    pub second_pad: Option<(u16, [u8; 4])>,
    pub extra_pads: [Option<(u16, [u8; 4])>; 6],
}

impl<F: ReadAt> Probe<F> {
    pub fn boot(
        source: &impl obelisk_media::Source<File = F>,
        path: &std::ffi::CStr,
        mut disc: Option<Disc<F>>,
    ) -> Result<Self, &'static str> {
        let mut file = source.open(path).map_err(|_| "Cannot open ROM0")?;
        let (mut rom, region, version) =
            firmware::read_rom(&mut file, || true).ok_or("Invalid 4 MiB ROM0 or ROMVER")?;
        rom.attach(source, path, || true);
        let nvm = firmware::companion(source, path, || true);
        let fw = firmware::Firmware {
            rom,
            region,
            settings: firmware::Settings::new(region, version, nvm.as_ref()),
            discs: DiscRegion::IfKnown(region),
        };
        let medium = if let Some(d) = disc.as_mut() {
            let Ok(record) = obelisk_media::DiscPolicy::Strict.boot_record(d) else {
                return Err("Invalid PS2 boot disc");
            };
            if record.console != Console::Ps2 {
                return Err("Invalid PS2 boot disc");
            }
            if record.region.is_some_and(|r| r != region) {
                return Err("Firmware and disc regions differ");
            }
            super::Medium::for_disc(d, record.serial)
        } else {
            super::Medium::EMPTY
        };
        let machine = Machine::boot(fw, medium).ok_or("Cannot allocate PS2 board")?;
        Ok(Self {
            guest: machine,
            disc,
            region,
            version,
            sectors: 0,
            audio_frames: 0,
            sticks: [128; 4],
            second_pad: None,
            extra_pads: [None; 6],
        })
    }

    pub fn field(&mut self, buttons: u16) -> Result<(), &'static str> {
        self.run_field(buttons, &mut [[0; 2]; 1024]).map(|_| ())
    }

    fn run_field(
        &mut self,
        buttons: u16,
        audio: &mut [[i16; 2]; 1024],
    ) -> Result<usize, &'static str> {
        let m = &mut self.guest;
        m.input(
            0,
            Some(Controller::DualShock { analog: true }),
            buttons,
            self.sticks,
        );
        for (i, pad) in std::iter::once(self.second_pad)
            .chain(self.extra_pads)
            .enumerate()
        {
            match pad {
                Some((buttons, axes)) => m.input(
                    i + 1,
                    Some(Controller::DualShock { analog: true }),
                    buttons,
                    axes,
                ),
                None => m.input(i + 1, None, 0, [128; 4]),
            }
        }
        let mut left = m.begin_field();
        while let Some(request) = m.run_budget(&mut left) {
            let mut data = [0; 2352];
            let disc = self.disc.as_mut().ok_or("Read from empty drive")?;
            request
                .read(disc, &mut data)
                .map_err(|_| "Sector read failed")?;
            m.supply(request, &data, true);
            self.sectors += 1;
        }
        let count = m.drain_audio(audio);
        self.audio_frames += count as u64;
        Ok(count)
    }

    pub fn pcs(&self) -> (u32, u32) {
        let m = &self.guest;
        (m.pc(), m.board.iop_cpu.pc())
    }

    pub fn take_unsupported_drive_command(&mut self) -> Option<u8> {
        self.guest.take_unsupported_drive_command()
    }

    pub fn frame(&mut self) -> (usize, usize, Vec<u32>) {
        let m = &mut self.guest;
        let (w, h) = m.board.gs.size();
        let mut pixels = vec![0; w * h];
        m.scanout(&mut pixels);
        (w, h, pixels)
    }

    /// Defer eligible primitives just as a hardware frontend would.
    pub fn enable_compute(&mut self) {
        self.guest.gs().enable_compute();
    }

    pub fn gs_mut(&mut self) -> &mut gpu_hal::gs::Reference {
        self.guest.gs()
    }

    pub fn bob(&self) -> bool {
        self.guest.bob
    }

    pub fn picture_rate(&self) -> f64 {
        self.guest.picture().field_rate
    }

    pub fn step_field(
        &mut self,
        buttons: u16,
        audio: &mut [[i16; 2]; 1024],
    ) -> Result<usize, &'static str> {
        self.run_field(buttons, audio)
    }

    #[cfg(feature = "ps2-metrics")]
    pub fn take_metrics(&mut self) -> super::FieldMetrics {
        self.guest.take_metrics()
    }

    /// Includes software scanout. Caller reuses both buffers across fields.
    pub fn measure_field(
        &mut self,
        buttons: u16,
        pixels: &mut [u32],
        audio: &mut [[i16; 2]; 1024],
    ) -> Result<(usize, usize, f64), &'static str> {
        let rate = self.guest.picture().field_rate;
        let count = self.run_field(buttons, audio)?;
        let (w, h) = self.guest.board.gs.size();
        let out = pixels.get_mut(..w * h).ok_or("Scanout buffer too small")?;
        self.guest.scanout(out);
        Ok((w * h, count, rate))
    }

    /// The first card uses the same data-only layout as frontend save RAM.
    /// Its persistent bytes are independent of the machine snapshot.
    pub fn card(&self) -> &[u8] {
        self.guest.board.iop.sio.card.as_slice()
    }

    pub fn card_mut(&mut self) -> &mut [u8] {
        self.guest.board.iop.sio.card.as_mut_slice()
    }

    // A raw frontend save remains independent of save RAM. In a private
    // probe recording, preserve the exact card seen by the guest's cached
    // filesystem at this boundary, including any in-flight transfers.
    const CARD_TAG: &[u8] = b"PS2CARD1";

    pub fn save_state(&mut self, path: &str, paired: bool) -> std::io::Result<()> {
        use emu_common::state::{State, Stream};
        use std::io::Write;
        let mut buf = vec![0u8; 64 << 20];
        let total = buf.len();
        let mut s = Stream::Write(&mut buf);
        self.guest.state(&mut s).unwrap();
        let used = total - s.remaining();
        let mut options = std::fs::File::options();
        options
            .write(true)
            .create(true)
            .truncate(true)
            .create_new(paired);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(path)?;
        if paired {
            file.write_all(Self::CARD_TAG)?;
            file.write_all(&(used as u64).to_le_bytes())?;
        }
        file.write_all(&self.sectors.to_le_bytes())?;
        file.write_all(&self.audio_frames.to_le_bytes())?;
        file.write_all(&buf[..used])?;
        if paired {
            file.write_all(self.card())?;
            file.sync_all()?;
        }
        Ok(())
    }

    /// Returns whether the snapshot contains its own memory card.
    pub fn load_state(&mut self, path: &str) -> Result<bool, &'static str> {
        use emu_common::state::{State, Stream};
        let mut data = std::fs::read(path).map_err(|_| "Cannot read PS2 state")?;
        if data.len() < 16 {
            return Err("Missing PS2 state header");
        }
        // Snapshots taken before the IPU rewrite end with its old 1529-byte state.
        if std::env::var_os("OBELISK_PS2_OLDIPU").is_some() {
            let mut fresh = vec![0u8; 1 << 16];
            let total = fresh.len();
            let mut s = Stream::Write(&mut fresh);
            super::ipu::Ipu::default().state(&mut s).unwrap();
            let used = total - s.remaining();
            let len = data
                .len()
                .checked_sub(1529)
                .ok_or("Missing old IPU state")?;
            data.truncate(len);
            data.extend_from_slice(&fresh[..used]);
        }
        if std::env::var_os("OBELISK_PS2_NOWAIT").is_some() {
            data.extend_from_slice(&[0; 4]);
        }
        if [
            "OBELISK_PS2_OLDGIF",
            "OBELISK_PS2_NOWAIT",
            "OBELISK_PS2_OLDIPU",
        ]
        .iter()
        .any(|key| std::env::var_os(key).is_some())
        {
            let mut buf = [0; 512];
            let total = buf.len();
            let mut s = Stream::Write(&mut buf);
            super::gif::Path3::default().state(&mut s).unwrap();
            let used = total - s.remaining();
            data.extend_from_slice(&buf[..used]);
        }
        // The machine uses the end of its stream to identify optional
        // device records. Keep the card outside that stream.
        let (data, card) = if data.starts_with(Self::CARD_TAG) {
            let used = u64::from_le_bytes(data[8..16].try_into().unwrap());
            let payload = &data[16..];
            let len = payload.len().checked_sub(self.card().len());
            let Some(len) = len.filter(|&n| n >= 16 && (n - 16) as u64 == used) else {
                return Err("Invalid paired PS2 snapshot length");
            };
            let (machine, card) = payload.split_at(len);
            (machine, Some(card))
        } else {
            (&data[..], None)
        };
        self.sectors = u64::from_le_bytes(data[..8].try_into().unwrap());
        self.audio_frames = u64::from_le_bytes(data[8..16].try_into().unwrap());
        let mut s = Stream::Read(&data[16..]);
        self.guest.state(&mut s).map_err(|_| "Invalid PS2 state")?;
        if s.remaining() != 0 {
            return Err("Unexpected data at end of PS2 state");
        }
        if let Some(bytes) = card {
            self.card_mut().copy_from_slice(bytes);
        }
        Ok(card.is_some())
    }
}

/// `ps2-debug` dump of memories and internal device registers.
#[cfg(feature = "ps2-debug")]
impl<F: ReadAt> Probe<F> {
    pub fn dump(&mut self, dir: &str) -> String {
        use std::fmt::Write;
        let m = &mut self.guest;
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(format!("{dir}/ee_ram.bin"), m.board.ram.as_slice()).unwrap();
        std::fs::write(format!("{dir}/iop_ram.bin"), m.board.iop.ram.as_slice()).unwrap();
        std::fs::write(format!("{dir}/spr.bin"), m.board.scratch.as_slice()).unwrap();
        let mut o = String::new();
        let c = &m.cpu;
        writeln!(o, "EE pc={:#010x} next={:#010x}", c.pc, c.next_pc).ok();
        for (i, r) in c.gpr.iter().enumerate() {
            writeln!(o, "  r{i}={:#034x}", r).ok();
        }
        writeln!(
            o,
            "EE cop0 status={:#010x} cause={:#010x} epc={:#010x} errorepc={:#010x} count={:#x} compare={:#x}",
            c.cop0.regs[12], c.cop0.regs[13], c.cop0.regs[14], c.cop0.regs[30], c.cop0.regs[9], c.cop0.regs[11]
        )
        .ok();
        let b = &mut m.board;
        fn dump_vu<const C: usize, const D: usize>(
            dir: &str,
            o: &mut String,
            n: usize,
            v: &cpu_r5900::vu::VuCore<C, D>,
        ) {
            std::fs::write(format!("{dir}/vu{n}_code.bin"), v.code().as_slice()).unwrap();
            std::fs::write(format!("{dir}/vu{n}_data.bin"), v.data.as_slice()).unwrap();
            writeln!(
                o,
                "VU{n} pc={:#x} running={} top={:#x} itop={:#x} vi={:04x?}",
                v.pc, v.running, v.top, v.itop, v.vi
            )
            .ok();
        }
        dump_vu(dir, &mut o, 0, &b.vu0);
        dump_vu(dir, &mut o, 1, &b.vu1);
        for (n, vif) in b.vif.iter().enumerate() {
            writeln!(o, "VIF{n} regs={:08x?}", vif.regs).ok();
        }
        writeln!(o, "XGKICK {:?}", b.kick).ok();
        writeln!(o, "INTC stat={:#x} mask={:#x}", b.regs.stat, b.regs.mask).ok();
        writeln!(
            o,
            "GS CSR={:#x} IMR={:#x} SIGLBLID={:#x}",
            b.gs.csr, b.gs.imr, b.gs.siglbl
        )
        .ok();
        for at in [0xe000u32, 0xe010, 0xe020, 0xe030, 0xe040, 0xe050, 0xe060] {
            writeln!(o, "DMAC {at:#x} = {:#010x}", b.dmac.reg(at, None)).ok();
        }
        writeln!(o, "DMAC enable={:#x}", b.dmac.enable(None)).ok();
        for (n, base) in [(5, 0xc000u32), (6, 0xc400), (7, 0xc800)] {
            let r: Vec<_> = (0..6).map(|i| b.dmac.reg(base + 16 * i, None)).collect();
            writeln!(o, "EE ch{n} chcr={:#010x} madr={:#010x} qwc={:#x} tadr={:#010x} asr0={:#x} asr1={:#x}", r[0], r[1], r[2], r[3], r[4], r[5]).ok();
        }
        let iop = &mut b.iop;
        writeln!(
            o,
            "SIF regs={:08x?} to_ee={} to_iop={}",
            iop.sif.debug_regs(),
            iop.sif.to_ee.debug_len(),
            iop.sif.to_iop.debug_len()
        )
        .ok();
        writeln!(
            o,
            "IOP I_STAT={:#x} I_MASK={:#x}",
            iop.interrupts.status(),
            iop.interrupts.mask()
        )
        .ok();
        for ch in [3usize, 4, 7, 9, 10] {
            let base = if ch < 7 {
                0x1f801080 + ch as u32 * 16
            } else {
                0x1f801500 + (ch as u32 - 7) * 16
            };
            let r: Vec<_> = (0..4).map(|i| iop.io(base + 4 * i, None)).collect();
            writeln!(
                o,
                "IOP ch{ch} madr={:#010x} bcr={:#010x} chcr={:#010x} tadr={:#010x}",
                r[0], r[1], r[2], r[3]
            )
            .ok();
        }
        for a in [0x1f8010f0u32, 0x1f8010f4, 0x1f801570, 0x1f801574] {
            writeln!(o, "IOP {a:#x} = {:#010x}", iop.io(a, None)).ok();
        }
        for core in 0..2usize {
            let base = 0x1f900000 + core * 0x400;
            writeln!(
                o,
                "SPU2 core{core} ADMAS(1b0)={:#x} ATTR(19a)={:#x} STATX(344)={:#x} MMIX(198)={:#x}",
                iop.spu.read(base + 0x1b0),
                iop.spu.read(base + 0x19a),
                iop.spu.read(base + 0x344),
                iop.spu.read(base + 0x198)
            )
            .ok();
            let active = iop.spu.debug_active(core);
            let vol: [u16; 8] = std::array::from_fn(|i| iop.spu.read(0x760 + 40 * core + 2 * i));
            let routes: [u16; 8] = std::array::from_fn(|i| iop.spu.read(base + 0x188 + 2 * i));
            writeln!(
                o,
                "SPU2 active={active:#08x} volumes={vol:04x?} routes={routes:04x?}"
            )
            .ok();
            for id in (0..24).filter(|id| active & (1 << id) != 0) {
                let voice: [u16; 8] = std::array::from_fn(|i| iop.spu.read(base + 16 * id + 2 * i));
                let addresses: [u16; 6] =
                    std::array::from_fn(|i| iop.spu.read(base + 0x1c0 + 12 * id + 2 * i));
                writeln!(
                    o,
                    "SPU2 voice={id} regs={voice:04x?} addresses={addresses:04x?}"
                )
                .ok();
            }
        }
        writeln!(
            o,
            "IPU cmd={:#x} ctrl={:#x} bp={:#x}",
            m.board.ipu.reg(0, None),
            m.board.ipu.reg(1, None),
            m.board.ipu.reg(2, None)
        )
        .ok();
        if super::debug_env("OBELISK_PS2_GPU_CASE") {
            let (bytes, passes) = m.board.gs.debug_submission();
            std::fs::write(format!("{dir}/gs_buffer.bin"), bytes).unwrap();
            for pass in passes {
                writeln!(o, "GS pass {pass:08x?}").ok();
            }
        }
        std::fs::write(format!("{dir}/gs_vram.bin"), m.board.gs.debug_vram()).unwrap();
        writeln!(
            o,
            "GIF stat={:#x} mode={:#x}",
            m.board.gif.status(),
            m.board.gif.mode
        )
        .ok();
        for (ch, base) in [
            (0u32, 0x8000u32),
            (1, 0x9000),
            (2, 0xa000),
            (8, 0xd000),
            (9, 0xd400),
            (3u32, 0xb000u32),
            (4, 0xb400),
        ] {
            writeln!(
                o,
                "EE ch{ch} chcr={:#x} madr={:#x} qwc={:#x} tadr={:#x}",
                m.board.dmac.reg(base, None),
                m.board.dmac.reg(base + 0x10, None),
                m.board.dmac.reg(base + 0x20, None),
                m.board.dmac.reg(base + 0x30, None)
            )
            .ok();
        }
        let ic = &m.board.iop_cpu;
        writeln!(
            o,
            "IOP pc={:#010x} sr={:#010x} cause={:#010x} epc={:#010x}",
            ic.pc(),
            ic.cp0(12),
            ic.cp0(13),
            ic.cp0(14)
        )
        .ok();
        for i in 0..32u8 {
            writeln!(o, "  ir{i}={:#010x}", ic.reg(i)).ok();
        }
        std::fs::write(format!("{dir}/regs.txt"), &o).unwrap();
        o
    }
}
