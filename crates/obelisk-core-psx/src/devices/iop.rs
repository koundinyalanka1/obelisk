//! PS1-compatible I/O registers and peripherals on the R3000 bus.
//! Console boards supply address translation, memory, and the DMA graphics endpoint.
use super::cdrom::{Cdrom, Tray};
use super::dma::{Dma, GpuPort, Register as DmaRegister, Service, Window};
use super::mdec::Mdec;
use super::raster::Video;
use super::sio::{LinkPort, Sio0};
use super::timing::{Register as TimingRegister, Timing};
use audio_spu::Spu;
use cpu_r3000a::{BusFault, Width};

const CDROM: u32 = 0x1f80_1800;
const SIO0: u32 = 0x1f80_1040;

pub(crate) enum Register {
    MdecData,
    MdecControl,
    Spu(usize),
    Cdrom(u32),
    Sio(u32),
    Link(u32),
    Dma(DmaRegister),
    Timing(TimingRegister),
}

impl Register {
    /// The common peripheral apertures in PS1 compatibility mode.
    pub(crate) fn decode(addr: u32, len: usize) -> Option<Self> {
        if addr & (len as u32 - 1) != 0 {
            return None;
        }
        match addr {
            0x1f80_1820 if len == 4 => Some(Self::MdecData),
            0x1f80_1824 if len == 4 => Some(Self::MdecControl),
            p @ 0x1f80_1c00..=0x1f80_1fff => Some(Self::Spu((p - 0x1f80_1c00) as usize)),
            p @ CDROM..=0x1f80_1803 if len == 1 => Some(Self::Cdrom(p - CDROM)),
            p @ SIO0..=0x1f80_104f => Some(Self::Sio(p - SIO0)),
            p @ 0x1f80_1050..=0x1f80_105f if len == 2 => Some(Self::Link(p - 0x1f80_1050)),
            p @ 0x1f80_1080..=0x1f80_10ff => DmaRegister::decode(p & !3).map(Self::Dma),
            p if len == 2 || len == 4 => TimingRegister::decode(p).map(Self::Timing),
            _ => None,
        }
    }
}

/// Shared I/O hardware in PS1 compatibility mode. The board provides RAM and graphics.
pub struct IopDevices {
    // Only live inside a board run. All observations see committed clocks.
    idle: Idle,
    mdec: Mdec,
    spu: Spu,
    pub(crate) cdrom: Cdrom,
    pub(crate) sio: Sio0,
    link: LinkPort,
    dma: Dma,
    pub(crate) timing: Timing,
}

#[derive(Clone, Copy)]
enum Idle {
    Off,
    Check,
    // SIO and CD clocks are idle. Only the SPU needs elapsed time.
    Queued(u32),
}

impl IopDevices {
    pub(crate) fn begin_run(&mut self) {
        debug_assert!(matches!(self.idle, Idle::Off));
        self.idle = Idle::Check;
    }

    pub(crate) fn end_run(&mut self) {
        self.flush_idle();
        self.idle = Idle::Off;
    }

    fn flush_idle(&mut self) {
        if let Idle::Queued(ticks) = self.idle {
            self.idle = Idle::Check;
            self.advance_spu(ticks);
        }
    }

    fn observe(&mut self, reg: &Register) {
        if matches!(
            reg,
            Register::Spu(_) | Register::Cdrom(_) | Register::Sio(_)
        ) {
            self.flush_idle();
        }
    }

    /// Powers on the compatible peripheral bank with the supplied drive state.
    pub fn power_on(tray: Tray) -> Option<Self> {
        Some(Self {
            idle: Idle::Off,
            mdec: Mdec::new(),
            spu: Spu::new()?,
            cdrom: Cdrom::new(tray),
            sio: Sio0::new()?,
            link: LinkPort::default(),
            dma: Dma::new(),
            timing: Timing::new(Video::RESET),
        })
    }

    pub(crate) fn reset(&mut self, video: Video) {
        self.idle = Idle::Off;
        self.mdec = Mdec::new();
        self.spu.reset();
        self.cdrom.reset();
        self.sio.reset();
        self.link = LinkPort::default();
        self.dma = Dma::new();
        self.timing = Timing::new(video);
    }

    // Neither DMA registers nor MDEC status change without a device or CPU
    // transaction. cpu_budget ends before a DMA grant or the next device event.
    pub(crate) fn stable_load(&self, address: u32, width: Width) -> Option<u32> {
        let bytes = bytes(width);
        let word = match address {
            0x1f80_1044..=0x1f80_1047 => self.sio.stable_status()?,
            0x1f80_1080..=0x1f80_10ff => self.dma.read(DmaRegister::decode(address & !3)?),
            0x1f80_1824 if bytes == 4 => self.mdec.status(),
            _ if bytes >= 2 => {
                u32::from(self.timing.stable_read(TimingRegister::decode(address)?)?)
            }
            _ => return None,
        };
        Some((word >> ((address & 3) * 8)) & width_mask(bytes))
    }

    /// Reads a physical peripheral address at the specified bus width.
    pub fn read(&mut self, addr: u32, width: Width) -> Result<u32, BusFault> {
        let len = bytes(width);
        let reg = Register::decode(addr, len).ok_or(BusFault::Unsupported)?;
        self.observe(&reg);
        match reg {
            Register::MdecData => self.mdec.read(),
            Register::MdecControl => Ok(self.mdec.status()),
            Register::Spu(off) => {
                let low = u32::from(self.spu.read16(off & !1));
                Ok(match len {
                    1 => (low >> ((off & 1) * 8)) & 0xff,
                    2 => low,
                    _ => low | (u32::from(self.spu.read16(off + 2)) << 16),
                })
            }
            Register::Cdrom(offset) => self
                .cdrom
                .read(offset)
                .map(u32::from)
                .map_err(|_| BusFault::Unsupported),
            Register::Link(offset) => self.link.read(offset).map(u32::from),
            Register::Sio(offset) => self
                .sio
                .read(offset, len)
                .map_err(|_| BusFault::Unsupported),
            Register::Dma(reg) => Ok((self.dma.read(reg) >> ((addr & 3) * 8)) & width_mask(len)),
            Register::Timing(reg) => Ok(u32::from(self.timing.read(reg))),
        }
    }

    /// Writes a physical peripheral address at the specified bus width.
    pub fn write(&mut self, addr: u32, width: Width, value: u32) -> Result<(), BusFault> {
        let len = bytes(width);
        let reg = Register::decode(addr, len).ok_or(BusFault::Unsupported)?;
        self.observe(&reg);
        match reg {
            Register::MdecData => self.mdec.write(value)?,
            Register::MdecControl => self.mdec.control(value),
            Register::Spu(off) => {
                if off & 1 == 0 {
                    self.spu
                        .write16(off, value as u16)
                        .map_err(|_| BusFault::Unsupported)?;
                    if len == 4 {
                        self.spu
                            .write16(off + 2, (value >> 16) as u16)
                            .map_err(|_| BusFault::Unsupported)?;
                    }
                }
            }
            Register::Link(offset) => self.link.write(offset, value as u16)?,
            Register::Sio(offset) => {
                let result = self.sio.write(offset, len, value);
                self.latch_sio_irq();
                result.map_err(|_| BusFault::Unsupported)?;
            }
            Register::Cdrom(offset) => {
                let result = self.cdrom.write(offset, value as u8);
                self.latch_cdrom_irq();
                result.map_err(|_| BusFault::Unsupported)?;
            }
            Register::Dma(reg) => {
                let shift = (addr & 3) * 8;
                self.write_dma(reg, value << shift, width_mask(len) << shift);
            }
            Register::Timing(reg) => self.timing.write(reg, value as u16),
        }
        Ok(())
    }

    /// Advances peripheral clocks and delivers their IRQ edges. DMA service
    /// also needs the board's RAM and graphics endpoint at arbitration time.
    pub fn advance(&mut self, ticks: u32) -> Result<(), BusFault> {
        self.timing.advance(ticks);
        self.dma.advance(ticks);
        // Never queue across a CD stream, serial event, audio DMA,
        // transfer, control change or armed sample IRQ. A sector cannot
        // arrive before a register access wakes the idle drive.
        match self.idle {
            Idle::Queued(ref mut elapsed) => {
                *elapsed += ticks;
                return Ok(());
            }
            Idle::Check
                if self.sio.idle()
                    && self.cdrom.idle()
                    && self.spu.ticks_to_event() == u32::MAX
                    && !self.dma.audio_armed() =>
            {
                self.idle = Idle::Queued(ticks);
                return Ok(());
            }
            _ => {}
        }
        self.advance_spu(ticks);
        let serial = self.advance_sio(ticks);
        let disc = self.advance_cdrom(ticks);
        serial.and(disc)
    }

    pub(crate) fn dma_armed(&self) -> bool {
        self.dma.armed()
    }

    #[cfg(test)]
    pub(crate) fn cpu_turn(&self) -> bool {
        self.dma.cpu_turn()
    }

    pub(crate) fn sole_channel_waiting(&self) -> bool {
        self.dma.sole_channel_waiting()
    }

    pub(crate) fn take_cpu_turn(&mut self) -> bool {
        self.dma.take_cpu_turn()
    }

    /// Only valid after DMA yielded the bus. No request can become ready
    /// before a channel resumes, a peripheral event occurs or the CPU does I/O.
    pub(crate) fn idle_budget(&self) -> u32 {
        let deadline = if matches!(self.idle, Idle::Queued(_)) {
            self.timing.ticks_to_event()
        } else {
            Self::peripheral_budget(&self.timing, &self.sio, &self.spu, &self.cdrom)
        };
        deadline.min(self.dma.ticks_to_resume())
    }

    fn peripheral_budget(timing: &Timing, sio: &Sio0, spu: &Spu, cd: &Cdrom) -> u32 {
        timing
            .ticks_to_event()
            .min(sio.ticks_to_event())
            .min(spu.ticks_to_event())
            .min(cd.ticks_to_event())
    }

    pub(crate) fn advance_spu(&mut self, ticks: u32) {
        self.spu
            .advance_with_cd(ticks, || self.cdrom.audio_sample());
        if self.spu.take_irq_edge() {
            self.timing.spu_irq();
        }
    }

    pub(crate) fn drain_audio(&mut self, out: &mut [[i16; 2]]) {
        self.spu.drain_audio(out);
    }

    /// Runs SIO0 and latches IRQ7 on an /ACK interrupt edge.
    pub(crate) fn advance_sio(&mut self, ticks: u32) -> Result<(), BusFault> {
        if self.sio.idle() {
            return Ok(());
        }
        let result = self.sio.advance(ticks);
        self.latch_sio_irq();
        result.map_err(|_| BusFault::Unsupported)
    }

    fn latch_sio_irq(&mut self) {
        if self.sio.take_irq_edge() {
            self.timing.sio_irq();
        }
    }

    /// Runs the CD controller and latches IRQ2 on an interrupt edge.
    pub(crate) fn advance_cdrom(&mut self, ticks: u32) -> Result<(), BusFault> {
        if self.cdrom.idle() {
            return Ok(());
        }
        let result = self.cdrom.advance(ticks);
        self.latch_cdrom_irq();
        result.map_err(|_| BusFault::Unsupported)
    }

    pub(crate) fn latch_cdrom_irq(&mut self) {
        if self.cdrom.take_irq_edge() {
            self.timing.cdrom_irq();
        }
    }

    fn latch_dma_irq(&mut self) {
        if self.dma.take_irq_edge() {
            self.timing.dma_irq();
        }
    }

    pub(crate) fn step_dma(
        &mut self,
        ram: &mut [u8],
        gpu: &mut impl GpuPort,
        stable_spu_read: bool,
        deadline: u32,
    ) -> Result<Option<Service>, BusFault> {
        if !self.dma.armed() {
            return Ok(None);
        }
        let service = self.dma.step_until(
            ram,
            gpu,
            &mut self.spu,
            &mut self.cdrom,
            &mut self.mdec,
            Window {
                stable_spu_read,
                deadline: |spu: &Spu, cd: &Cdrom| {
                    if deadline <= 2 {
                        return deadline;
                    }
                    if matches!(self.idle, Idle::Queued(_)) {
                        return deadline.min(self.timing.ticks_to_event());
                    }
                    deadline.min(Self::peripheral_budget(&self.timing, &self.sio, spu, cd))
                },
            },
        )?;
        self.latch_dma_irq();
        Ok(service)
    }
    pub(crate) fn write_dma(&mut self, reg: DmaRegister, value: u32, mask: u32) {
        self.flush_idle();
        self.dma.write(reg, value, mask);
        self.latch_dma_irq();
    }
}

pub(crate) fn width_mask(len: usize) -> u32 {
    u32::MAX >> ((4 - len) * 8)
}

pub(crate) fn bytes(width: Width) -> usize {
    match width {
        Width::Byte => 1,
        Width::Half => 2,
        Width::Word => 4,
    }
}

emu_common::state_fields!(IopDevices, mdec, spu, cdrom, sio, link, dma, timing);

#[cfg(test)]
mod idle_tests {
    use super::*;
    use emu_common::state::{State, Stream};

    fn snapshot(io: &mut IopDevices) -> Vec<u8> {
        let mut data = vec![0; 2 << 20];
        io.state(&mut Stream::Write(&mut data)).unwrap();
        data
    }

    #[test]
    fn deferred_samples_commit_before_io_dma_and_return_to_the_board() {
        let mut plain = IopDevices::power_on(Tray::Open).unwrap();
        let mut grouped = IopDevices::power_on(Tray::Open).unwrap();
        for address in [0x1f80_1dae, SIO0 + 4, CDROM, 0x1f80_10f0, 0] {
            grouped.begin_run();
            for ticks in [1, 31, 735, 1, 768, 26] {
                plain.advance(ticks).unwrap();
                grouped.advance(ticks).unwrap();
                assert_eq!(plain.idle_budget(), grouped.idle_budget());
            }
            assert!(matches!(grouped.idle, Idle::Queued(1562)));
            for io in [&mut plain, &mut grouped] {
                match address {
                    0 => (),
                    CDROM => {
                        io.read(address, Width::Byte).unwrap();
                    }
                    0x1f80_10f0 => io.write(address, Width::Word, 0x0765_4321).unwrap(),
                    _ => {
                        io.read(address, Width::Half).unwrap();
                    }
                }
            }
            if address != 0 {
                assert!(matches!(grouped.idle, Idle::Check));
            }
            grouped.end_run();
            assert!(snapshot(&mut plain) == snapshot(&mut grouped));
        }
    }

    #[test]
    fn pending_cd_audio_dma_and_sample_interrupts_keep_running() {
        for channel in [3, 4] {
            let mut io = IopDevices::power_on(Tray::Open).unwrap();
            io.begin_run();
            io.advance(1).unwrap();
            io.write(0x1f80_10f0, Width::Word, 8 << (channel * 4))
                .unwrap();
            io.write(0x1f80_1088 + channel * 16, Width::Word, 1 << 24)
                .unwrap();
            io.advance(1).unwrap();
            assert!(matches!(io.idle, Idle::Check));
            io.end_run();
        }
        let mut io = IopDevices::power_on(Tray::Open).unwrap();
        io.begin_run();
        io.advance(767).unwrap();
        io.write(0x1f80_1daa, Width::Half, 0x8040).unwrap();
        assert_eq!(io.idle_budget(), 1);
        io.advance(1).unwrap();
        assert!(matches!(io.idle, Idle::Check));
        io.end_run();
    }
}
