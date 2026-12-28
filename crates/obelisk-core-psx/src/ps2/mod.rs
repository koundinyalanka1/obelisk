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
mod bus;
mod cdvd;
mod dmac;
mod ee_bus;
mod expansion;
pub(crate) mod firmware;
mod gif;
mod hle_elf;
mod iop_bus;
mod iop_lead;
mod ipu;
mod ohci;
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
    /// VIF1 conflicts, cycles replayed on rewind and speculative cycles discarded.
    pub vif_rewinds: [u64; 3],
    /// PATH1 reads served from the mark, rewinds, replayed and discarded cycles.
    pub path1_reads: [u64; 4],
    /// DMA snapshots, accepted runs and cycles, misses, stale results.
    pub vu_worker: [u64; 5],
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
mod vu_worker;

/// Whether the `ps2-debug` trace named by the environment variable `name`
/// is on. Without the feature this is a constant `false`, so the traces
/// stay compiled in every build and cost nothing outside debug builds.
#[inline]
pub(crate) fn debug_env(name: &str) -> bool {
    #[cfg(not(feature = "ps2-debug"))]
    {
        let _ = name;
        false
    }
    #[cfg(feature = "ps2-debug")]
    {
        const NAMES: [&str; 19] = [
            "OBELISK_PS2_TRACE",
            "OBELISK_PS2_PAD",
            "OBELISK_PS2_CARD",
            "OBELISK_PS2_DMATAG",
            "OBELISK_PS2_RPC",
            "OBELISK_PS2_ADMA",
            "OBELISK_PS2_SERIAL",
            "OBELISK_PS2_LOCKSTEP",
            "OBELISK_PS2_PROFILE",
            "OBELISK_PS2_IOP_IRQ",
            "OBELISK_PS2_EXCEPTION",
            "OBELISK_PS2_SYSCALL",
            "OBELISK_PS2_VU",
            "OBELISK_PS2_MPG",
            "OBELISK_PS2_CSR",
            "OBELISK_PS2_IPU",
            "OBELISK_PS2_XGKICK",
            "OBELISK_PS2_GPU_CASE",
            "OBELISK_PS2_DRAWS",
        ];
        static FLAGS: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
        let bits = *FLAGS.get_or_init(|| {
            let mut mask = 0u32;
            for (i, key) in NAMES.iter().enumerate() {
                if std::env::var_os(key).is_some() {
                    mask |= 1 << i;
                }
            }
            mask
        });
        match name {
            "OBELISK_PS2_TRACE" => bits & (1 << 0) != 0,
            "OBELISK_PS2_PAD" => bits & (1 << 1) != 0,
            "OBELISK_PS2_CARD" => bits & (1 << 2) != 0,
            "OBELISK_PS2_DMATAG" => bits & (1 << 3) != 0,
            "OBELISK_PS2_RPC" => bits & (1 << 4) != 0,
            "OBELISK_PS2_ADMA" => bits & (1 << 5) != 0,
            "OBELISK_PS2_SERIAL" => bits & (1 << 6) != 0,
            "OBELISK_PS2_LOCKSTEP" => bits & (1 << 7) != 0,
            "OBELISK_PS2_PROFILE" => bits & (1 << 8) != 0,
            "OBELISK_PS2_IOP_IRQ" => bits & (1 << 9) != 0,
            "OBELISK_PS2_EXCEPTION" => bits & (1 << 10) != 0,
            "OBELISK_PS2_SYSCALL" => bits & (1 << 11) != 0,
            "OBELISK_PS2_VU" => bits & (1 << 12) != 0,
            "OBELISK_PS2_MPG" => bits & (1 << 13) != 0,
            "OBELISK_PS2_CSR" => bits & (1 << 14) != 0,
            "OBELISK_PS2_IPU" => bits & (1 << 15) != 0,
            "OBELISK_PS2_XGKICK" => bits & (1 << 16) != 0,
            "OBELISK_PS2_GPU_CASE" => bits & (1 << 17) != 0,
            "OBELISK_PS2_DRAWS" => bits & (1 << 18) != 0,
            _ => std::env::var_os(name).is_some(),
        }
    }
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
    pub layer_break: Option<u32>,
    pub tracks: [u32; 99],
    pub track_count: u8,
}
impl Medium {
    pub const EMPTY: Self = Self {
        kind: 0,
        serial_letters: [0; 4],
        serial_number: 0,
        leadout: 0,
        layer_break: None,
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
            layer_break: disc.layer_break(),
            tracks,
            track_count: count as u8,
        }
    }
}

pub(crate) struct Machine {
    cpu: Cpu,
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

struct Board {
    ram: PageRam<RAM_SIZE>,
    scratch: PageRam<SCRATCH_SIZE>,
    rom: Option<firmware::Rom>,
    gs: Reference,
    vu0: Box<Vu0>,
    vu1: Box<Vu1>,
    vu0_cache: Box<cpu_r5900::vu::Vu0Cache>,
    // One entry per 8-byte pair. A shorter bank aliases hot routines
    // spaced 4 KiB apart and repeatedly loses the verified VIF window.
    vu1_cache: Box<cpu_r5900::vu::Vu1Cache>,
    lead: bus::Lead,
    vu_worker: Option<Box<vu_worker::Worker>>,
    kick: Option<u16>,
    lockstep: bool,
    // Local to host execution. Invalidate EE wait hints after RAM or SPR DMA.
    #[cfg(feature = "ps2-metrics")]
    metrics: FieldMetrics,
    dma_writes: u64,
    // EE cycles left in this field, where a snapshot can be taken.
    horizon: u32,
    // The current grant, all host-only. A busy bus needs exact two-cycle
    // grants, which the devices run after the EE or, during a wait, first.
    busy: bool,
    phase: u32,
    /// The longest window for the EE, which grows while the EE uses it up.
    stretch: u32,
    issued: u32,
    // An EE load has to wait for the devices, as in a loop that polls them.
    polled: std::cell::Cell<bool>,
    // EE cycles before a device can change what an instruction observes,
    // and the memory it must not touch from then on.
    exact: u32,
    guards: bus::Guards,
    // Interrupt lines to watch, and the cycles on which they were requested.
    lines: u32,
    raised: [Option<u32>; 2],
    // EE cycles in which VIF0 leaves VU0 alone, and cycles that VU0 has
    // already spent in the current grant.
    vu0_window: u32,
    vu0_done: u32,
    // Interrupt lines that may rise during a burst without ending it.
    unseen: u32,
    dmac: dmac::Dmac,
    vif: [vif::Vif; 2],
    gif: gif::Gif,
    ipu: ipu::Ipu,
    iop: Box<Iop>,
    iop_cpu: cpu_r3000a::Cpu,
    ahead: iop_lead::IopLead,
    regs: Registers,
}
#[derive(Default)]
struct Registers {
    pal: bool,
    blank_ticks: u32,
    // One-based HBLANK count while an EXTWRITE is active, zero otherwise.
    feedback_line: u16,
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
    /// EE cycles that a new INTC and a new DMAC request have spent on their
    /// way to the core; zero when none is in flight.
    irq_wait: [u16; 2],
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
        self.board.sync_iop();
        self.cpu.state(s)?;
        self.board.iop_cpu.state(s)?;
        s.option(&mut self.interrupted, Cpu::power_on)?;
        self.fraction.state(s)?;
        self.credit.state(s)?;
        self.beam.state(s)?;
        self.halt.state(s)?;
        self.ticks.state(s)?;
        let b = &mut self.board;
        b.sync_vu1();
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
        b.gif.state(&mut b.gs, s)?;
        b.ipu.state(s)?;
        // Keep these extensions at the end for older debug snapshots.
        b.regs.irq_wait.state(s)?;
        b.gif.fifo.state(s)?;
        if s.reading() && s.remaining() == 0 {
            // Snapshots from before the USB host extension.
            b.iop.usb = ohci::Ohci::default();
        } else {
            b.iop.usb.state(s)?;
        }
        // The optional suffix is positional. Writing a later extension
        // includes its predecessors, even when their values are all zero.
        let cache = b.iop.cache_control != 0;
        let sio = cache || b.iop.sio.registers != Default::default();
        let ssbus = sio || b.iop.ssbus != [[0; 9]; 2];
        let feedback = ssbus || b.regs.feedback_line != 0;
        let expansion = feedback || b.iop.expansion != Default::default();
        if s.reading() && s.remaining() == 0 {
            b.iop.sio.taps = Default::default();
        } else if s.reading()
            || expansion
            || b.iop.sio.taps.attached(0)
            || b.iop.sio.taps.attached(1)
        {
            b.iop.sio.taps.state(s)?;
        }
        if s.reading() && s.remaining() == 0 {
            b.iop.expansion = Default::default();
        } else if s.reading() || expansion {
            b.iop.expansion.state(s)?;
        }
        if s.reading() && s.remaining() == 0 {
            b.regs.feedback_line = 0;
        } else if s.reading() || feedback {
            b.regs.feedback_line.state(s)?;
        }
        if s.reading() && s.remaining() == 0 {
            b.iop.ssbus = Default::default();
        } else if s.reading() || ssbus {
            b.iop.ssbus.state(s)?;
        }
        if s.reading() && s.remaining() == 0 {
            b.iop.sio.registers = Default::default();
        } else if s.reading() || sio {
            b.iop.sio.registers.state(s)?;
        }
        if s.reading() && s.remaining() == 0 {
            b.iop.cache_control = 0;
        } else if s.reading() || cache {
            b.iop.cache_control.state(s)?;
        }
        if b.regs
            .timers
            .iter()
            .any(|t| t[0] > 65535 || t[2] > 65535 || t[4] >= 512)
            || b.regs.blank_ticks > EE_HZ as u32 / 50
            || b.regs.waiting > 32
            || b.iop.cache_control & iop_bus::CACHE_ZERO_BITS != 0
            || b.regs.feedback_line > 626
            || b.regs
                .irq_wait
                .iter()
                .any(|&n| u32::from(n) > scheduler::IRQ_LATENCY)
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
            if debug_env("OBELISK_PS2_VU_WORKER")
                && !m.board.lockstep()
                && !debug_env("OBELISK_PS2_VU")
            {
                m.board.vu_worker = vu_worker::Worker::new();
                if m.board.vu_worker.is_some() {
                    eprintln!("PS2 VU1 worker enabled");
                }
            }
        }
        Some(m)
    }
    fn new(fw: Option<firmware::Firmware>, medium: impl Into<Medium>) -> Option<Box<Self>> {
        let region = fw.as_ref().map(|f| f.region);
        let identity = fw.as_ref().map_or([0; 20], |f| f.rom.identity());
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
            vu0_cache: Box::default(),
            vu1_cache: Box::default(),
            lead: Default::default(),
            vu_worker: None,
            kick: None,
            lockstep: debug_env("OBELISK_PS2_LOCKSTEP"),
            #[cfg(feature = "ps2-metrics")]
            metrics: Default::default(),
            dma_writes: 0,
            horizon: 0,
            busy: false,
            phase: 0,
            issued: 0,
            polled: false.into(),
            exact: u32::MAX,
            stretch: bus::BURST_LIMIT,
            guards: Default::default(),
            lines: 0,
            raised: [None; 2],
            vu0_window: u32::MAX,
            vu0_done: 0,
            unseen: 0,
            dmac: Default::default(),
            gif: Default::default(),
            vif: Default::default(),
            ipu: Default::default(),
            iop,
            iop_cpu: cpu_r3000a::Cpu::power_on_iop(),
            ahead: Default::default(),
            regs: Default::default(),
        };
        Some(Box::new(Self {
            cpu: Cpu::power_on(),
            interrupted: None,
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
        b.lead = Default::default();
        b.kick = None;
        b.dmac = Default::default();
        b.gif.reset(&mut b.gs);
        b.vif = Default::default();
        b.ipu = Default::default();
        b.regs = Default::default();
        self.cpu = Cpu::power_on();
        self.interrupted = None;
        b.iop_cpu = cpu_r3000a::Cpu::power_on_iop();
        b.ahead = Default::default();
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
