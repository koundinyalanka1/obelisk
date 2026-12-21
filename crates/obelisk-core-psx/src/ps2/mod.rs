//! PS2 board. Both processors execute against one board-owned copy of
//! ROM0, IOP RAM and SIF. Only the frontend session touches host files.
pub use crate::devices::cdrom::Tray;
pub use crate::devices::iop::IopDevices as Ps1ModeIo;
use crate::playstation::DiscRequest;
use crate::ps1::{Halt, Picture};
use cpu_r5900::{Cpu, Vu0, Vu1};
use emu_common::{PageRam, state::State};
use gpu_hal::gs::Reference;
use iop_bus::Iop;
use obelisk_media::{ElfImage, Region};

#[cfg(feature = "reference")]
pub mod bringup;
mod cdvd;
mod dmac;
mod ee_bus;
pub(crate) mod firmware;
mod gif;
mod hle_elf;
mod iop_bus;
mod ipu;
#[cfg(feature = "ps2-debug")]
mod profile;
#[cfg(feature = "ps2-metrics")]
/// Non-architectural field counters. Collect after display or software scanout.
#[derive(Debug, Default)]
pub struct FieldMetrics {
    pub grants: [u64; 4],
    pub scalar: u64,
    pub exceptions: u64,
    pub wait_ticks: u64,
    pub wait_vu_cycles: u64,
    pub concurrent_unpack: u64,
    pub probes: u64,
    pub hits: u64,
    pub vu: [u64; 2],
    pub stalls: u64,
    pub dma: [u64; 10],
    pub grouped: [u64; 10],
    pub unpack: [u64; 2],
    pub iop_bursts: u64,
    pub deferred: u64,
    pub mix_blocks: u64,
    pub macroblocks: u64,
    pub gs: gpu_hal::gs::Activity,
}

mod scheduler;
mod sif;
mod sio2;
mod vif;

/// Whether the `ps2-debug` trace named by the environment variable `name`
/// is on. Without the feature this is a constant `false`, so the traces
/// stay compiled in every build and cost nothing outside debug builds.
#[inline]
pub(crate) fn debug_env(name: &str) -> bool {
    cfg!(feature = "ps2-debug") && std::env::var_os(name).is_some()
}

pub const RAM_SIZE: usize = 32 << 20;
pub const CARD_SIZE: usize = 8 << 20;
pub const SCRATCH_SIZE: usize = 16384;
pub const AUDIO_HZ: u32 = 48000;
pub const EE_HZ: u64 = 294912000;

#[derive(Clone, Copy)]
pub(crate) struct Medium {
    pub kind: u8,
    pub serial_letters: [u8; 4],
    pub serial_number: u32,
    pub leadout: u32,
    pub tracks: [u32; 99],
    pub track_count: u8,
}
impl Medium {
    pub const EMPTY: Self = Self {
        kind: 0,
        serial_letters: [0; 4],
        serial_number: 0,
        leadout: 0,
        tracks: [0; 99],
        track_count: 0,
    };

    pub fn for_disc(
        disc: &obelisk_media::Disc<impl obelisk_media::ReadAt>,
        serial: Option<obelisk_media::DiscSerial>,
    ) -> Self {
        let toc = disc.toc();
        let starts = toc.starts();
        let mut tracks = [0; 99];
        let count = starts.len().min(99);
        tracks[..count].copy_from_slice(&starts[..count]);
        let (serial_letters, serial_number) = serial.unwrap_or(([0; 4], 0));
        Self {
            kind: if disc.dvd() { 0x14 } else { 0x12 },
            serial_letters,
            serial_number,
            leadout: toc.leadout(),
            tracks,
            track_count: count as u8,
        }
    }
}

pub(crate) struct Machine {
    cpu: Cpu,
    iop_cpu: cpu_r3000a::Cpu,
    interrupted: Option<Cpu>,
    board: Board,
    image: Option<ElfImage>,
    pub identity: [u8; 20],
    region: Option<Region>,
    pub bob: bool,
    fraction: u64,
    credit: u32,
    beam: u64,
    halt: Option<Halt>,
    pub ticks: u64,
    pub skipped: u64,
    #[cfg(feature = "ps2-debug")]
    profile: Option<Box<profile::Profile>>,
}

// Host-only source guard. stream_bytes spans the verified source, including partial grants.
#[derive(Clone, Copy)]
enum DmaStream {
    Path3(u32),
    Vif1(u32),
}

struct Board {
    ram: PageRam<RAM_SIZE>,
    scratch: PageRam<SCRATCH_SIZE>,
    rom: Option<firmware::Rom>,
    gs: Reference,
    vu0: Box<Vu0>,
    vu1: Box<Vu1>,
    decode: Box<cpu_r5900::DecodeCache>,
    vu0_cache: Box<cpu_r5900::vu::AccessCache>,
    // One entry per 8-byte pair. A shorter bank aliases hot routines
    // spaced 4 KiB apart and repeatedly loses the verified VIF window.
    vu1_cache: Box<cpu_r5900::vu::PairCache<2048>>,
    kick: Option<u16>,
    // Local to host execution. Invalidate EE wait hints after RAM or SPR DMA.
    #[cfg(feature = "ps2-metrics")]
    metrics: FieldMetrics,
    dma_writes: u64,
    stream: Option<DmaStream>,
    stream_bytes: u32,
    iop_window: u32,
    group_local: bool,
    // Verified VU1 cycles while every DMA channel is blocked.
    local_vu: u32,
    // Nonzero holds the original bus slice until the EE wait validates.
    wait_bus: u32,
    issued_vu: u32,
    dmac: dmac::Dmac,
    vif: [vif::Vif; 2],
    gif: gif::Gif,
    ipu: ipu::Ipu,
    iop: Box<Iop>,
    regs: Registers,
}
#[derive(Default)]
struct Registers {
    pal: bool,
    blank_ticks: u32,
    stat: u32,
    mask: u32,
    timers: [[u32; 5]; 4],
    mch: u32,
    rdram_data: u32,
    device: u32,
    exit: bool,
    heap: u32,
    sema: [Option<u32>; 32],
    waiting: u32,
    handlers: [[u32; 16]; 2],
    /// EE cycles a newly raised INTC or DMAC request has spent on its way
    /// to the core; zero when none is in flight.
    irq_wait: u32,
    // Derived from CSR and IMR at scheduler boundaries and on restore.
    gs_asserted: bool,
}
emu_common::state_fields!(
    Registers,
    pal,
    blank_ticks,
    stat,
    mask,
    timers,
    mch,
    rdram_data,
    device,
    exit,
    heap,
    sema,
    waiting,
    handlers
);
impl State for Machine {
    fn state(&mut self, s: &mut emu_common::state::Stream<'_>) -> emu_common::state::Result {
        self.cpu.state(s)?;
        self.iop_cpu.state(s)?;
        s.option(&mut self.interrupted, Cpu::power_on)?;
        self.fraction.state(s)?;
        self.credit.state(s)?;
        self.beam.state(s)?;
        self.halt.state(s)?;
        self.ticks.state(s)?;
        let b = &mut self.board;
        b.regs.state(s)?;
        b.ram.state(s)?;
        b.scratch.state(s)?;
        b.iop.state(s)?;
        b.gs.state(s)?;
        if s.reading() {
            b.regs.gs_asserted = b.gs_irq();
        }
        b.vu0.state(s)?;
        b.vu1.state(s)?;
        b.kick.state(s)?;
        b.dmac.state(s)?;
        b.vif.state(s)?;
        b.gif.state(s)?;
        b.ipu.state(s)?;
        // Keep these extensions at the end for older debug snapshots.
        b.regs.irq_wait.state(s)?;
        b.gif.fifo.state(s)?;
        if b.regs
            .timers
            .iter()
            .any(|t| t[0] > 65535 || t[2] > 65535 || t[4] >= 512)
            || b.regs.blank_ticks > EE_HZ as u32 / 50
            || b.regs.waiting > 32
            || b.regs.irq_wait > scheduler::IRQ_LATENCY
            || self.fraction >= 60000
            || self.credit >= 8
            || self.beam >= EE_HZ * 1001
        {
            return Err(emu_common::state::InvalidState);
        }
        Ok(())
    }
}
impl From<u8> for Medium {
    fn from(kind: u8) -> Self {
        Self {
            kind,
            leadout: if kind == 0 { 0 } else { 200_000 },
            track_count: u8::from(kind != 0),
            ..Self::EMPTY
        }
    }
}

impl Machine {
    #[cfg(feature = "ps2-metrics")]
    pub fn take_metrics(&mut self) -> FieldMetrics {
        let b = &mut self.board;
        let mut result = std::mem::take(&mut b.metrics);
        result.gs = b.gs.take_activity();
        result.mix_blocks = std::mem::take(&mut b.iop.mix_blocks);
        result.macroblocks = std::mem::take(&mut b.ipu.macroblocks);
        for v in &mut b.vif {
            for (total, n) in result
                .unpack
                .iter_mut()
                .zip(std::mem::take(&mut v.unpack_counts))
            {
                *total += n;
            }
        }
        result
    }
    pub fn load_elf(image: ElfImage) -> Option<Box<Self>> {
        let mut m = Self::new(None, Medium::EMPTY)?;
        m.identity = emu_common::sha1(&image.bytes);
        m.image = Some(image);
        m.initialize();
        Some(m)
    }
    pub fn boot(fw: firmware::Firmware, medium: Medium) -> Option<Box<Self>> {
        let mut m = Self::new(Some(fw), medium)?;
        m.initialize();
        if medium.kind != 0 && !debug_env("OBELISK_PS2_SERIAL") {
            m.board.gs.enable_threaded();
        }
        Some(m)
    }
    fn new(fw: Option<firmware::Firmware>, medium: impl Into<Medium>) -> Option<Box<Self>> {
        let region = fw.as_ref().map(|f| f.region);
        let identity = fw
            .as_ref()
            .map_or([0; 20], |f| emu_common::sha1(f.rom.as_slice()));
        let mut iop = Box::new(Iop::new(medium)?);
        if let Some(fw) = &fw {
            iop.cdvd.configure(fw.settings);
        }
        let board = Board {
            ram: PageRam::new()?,
            scratch: PageRam::new()?,
            rom: fw.map(|f| f.rom),
            gs: Reference::new()?,
            vu0: Box::default(),
            vu1: Box::default(),
            decode: Box::default(),
            vu0_cache: Box::default(),
            vu1_cache: Box::default(),
            kick: None,
            #[cfg(feature = "ps2-metrics")]
            metrics: Default::default(),
            dma_writes: 0,
            stream: None,
            stream_bytes: 64,
            iop_window: 8,
            group_local: false,
            local_vu: 0,
            wait_bus: 0,
            issued_vu: 0,
            dmac: Default::default(),
            gif: Default::default(),
            vif: Default::default(),
            ipu: Default::default(),
            iop,
            regs: Default::default(),
        };
        Some(Box::new(Self {
            cpu: Cpu::power_on(),
            interrupted: None,
            iop_cpu: cpu_r3000a::Cpu::power_on_iop(),
            board,
            image: None,
            identity,
            region,
            bob: false,
            fraction: 0,
            credit: 0,
            beam: 0,
            halt: None,
            ticks: 0,
            skipped: 0,
            #[cfg(feature = "ps2-debug")]
            profile: debug_env("OBELISK_PS2_PROFILE").then(|| Box::new(profile::Profile::new())),
        }))
    }
    fn initialize(&mut self) {
        let b = &mut self.board;
        b.regs.pal = self.region == Some(Region::Europe);
        if let Some(file) = &self.image {
            for seg in &file.segments {
                let start = seg.address as usize & 0xfffffff;
                let target = &mut b.ram.as_mut_slice()[start..start + seg.memory_size as usize];
                target.fill(0);
                if seg.file_size != 0 {
                    target[..seg.file_size as usize].copy_from_slice(
                        &file.bytes[seg.offset as usize..][..seg.file_size as usize],
                    );
                }
            }
            self.cpu = Cpu::new(file.entry);
            self.cpu.cop0.regs[12] |= 0x10c01;
            self.cpu.write(29, 0x01fff000);
            self.cpu.write(28, file.gp as u64);
            b.dmac.reg(0xe000, Some(1));
        }
    }
    pub fn reset(&mut self) {
        let b = &mut self.board;
        b.ram.as_mut_slice().fill(0);
        b.scratch.as_mut_slice().fill(0);
        b.iop.reset();
        b.gs.reset();
        *b.vu0 = Vu0::default();
        *b.vu1 = Vu1::default();
        b.kick = None;
        b.dmac = Default::default();
        b.gif = Default::default();
        b.vif = Default::default();
        b.ipu = Default::default();
        b.regs = Default::default();
        self.cpu = Cpu::power_on();
        self.interrupted = None;
        self.iop_cpu = cpu_r3000a::Cpu::power_on_iop();
        self.fraction = 0;
        self.credit = 0;
        self.beam = 0;
        self.halt = None;
        self.ticks = 0;
        self.skipped = 0;
        self.initialize()
    }
    pub fn picture(&self) -> Picture {
        let (width, height) = self.board.gs.size();
        Picture {
            width,
            height,
            field_rate: if self.board.regs.pal {
                50.
            } else {
                60000. / 1001.
            },
        }
    }
    pub fn gs(&mut self) -> &mut Reference {
        &mut self.board.gs
    }
    pub fn scanout(&mut self, pixels: &mut [u32]) {
        self.board.gs.scanout(pixels, self.bob)
    }
    pub fn ram_ptr(&mut self) -> *mut u8 {
        self.board.ram.as_mut_ptr()
    }
    pub fn card_ptr(&mut self) -> *mut u8 {
        self.board.iop.sio.card.as_mut_ptr()
    }
    pub fn scratch_ptr(&mut self) -> *mut u8 {
        self.board.scratch.as_mut_ptr()
    }
    pub fn mount(&mut self, medium: Medium) {
        self.board.iop.drive(|c| c.mount(medium))
    }
    pub fn take_unsupported_drive_command(&mut self) -> Option<u8> {
        self.board.iop.cdvd.take_unsupported()
    }
    pub fn supply(&mut self, request: DiscRequest, data: &obelisk_media::CdSector, ok: bool) {
        let buf: &[u8] = match request {
            DiscRequest::User2048(_) => &data[..2048],
            DiscRequest::Cd2352(_) => data,
        };
        self.board.iop.drive(|c| c.supply(buf, ok))
    }
    pub fn drain_audio(&mut self, out: &mut [[i16; 2]]) -> usize {
        self.board.iop.spu.drain_audio(out)
    }
    pub fn input(
        &mut self,
        port: usize,
        model: Option<crate::ps1::Controller>,
        buttons: u16,
        sticks: [u8; 4],
    ) {
        self.board.iop.sio.input(port, model, buttons, sticks)
    }
    pub fn rumble(&self, port: usize) -> crate::ps1::Rumble {
        self.board.iop.sio.rumble(port)
    }
    pub fn halt(&self) -> Option<Halt> {
        self.halt
    }
    pub fn pc(&self) -> u32 {
        self.cpu.pc
    }
}
