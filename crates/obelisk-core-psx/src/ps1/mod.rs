use cpu_r3000a::{Cpu, Step};
use obelisk_media::ReadAt;

use crate::devices::{gte, raster, timing};
use bus::Ps1Bus;
use exe::Executable;
use raster::{AUDIO_FRAME, MAX_FIELD, Video};

mod bus;
mod exe;
mod firmware;

#[cfg(test)]
mod tests;

pub use crate::devices::cdrom::Tray;
pub use crate::devices::sio::{CARD_SIZE, Controller, Rumble, STICKS_CENTERED};
pub use bus::Access;
pub(crate) use bus::{SCRATCH_BASE, SCRATCH_SIZE};
pub use exe::LoadError;
pub use firmware::{BIOS_SIZE, Firmware, FirmwareError, Kind, Known, Region, identify};
#[cfg(test)]
use raster::{FIELD_RATE_DEN, FIELD_RATE_NUM};
pub use raster::{HEIGHT, MAX_HEIGHT, MAX_PIXELS, MAX_WIDTH, PIXELS, WIDTH};

pub const RAM_SIZE: usize = 2 * 1024 * 1024;
pub const AUDIO_HZ: u32 = 44_100;
/// Audio frames of the longest field, a 314-line PAL one.
pub const MAX_AUDIO_FRAMES: usize = MAX_FIELD.div_ceil(AUDIO_FRAME) as usize;

/// The size and rate of the field `run_frame` last ran.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Picture {
    pub width: usize,
    pub height: usize,
    /// Fields per second of its display mode. An interlaced mode averages
    /// its short and long fields.
    pub field_rate: f64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Halt {
    /// A synchronous exception in a direct boot, which has no kernel to
    /// handle it. Under firmware every exception goes to the guest.
    Exception { pc: u32, code: u8 },
    /// An instruction, device or access the model does not implement, with
    /// the bus access it refused, if it was one.
    Unsupported { pc: u32, access: Option<Access> },
}

/// How the machine starts: by copying a PS-X EXE into RAM and entering it,
/// or at the firmware's reset vector.
enum Boot {
    Executable(Executable),
    Firmware(Option<Region>),
}

#[derive(Default)]
pub(crate) struct SampledTime {
    pub calls: u64,
    pub timed: u64,
    pub ns: u64,
}

impl SampledTime {
    fn record(&mut self, start: Option<std::time::Instant>) {
        self.calls += 1;
        if let Some(start) = start {
            self.ns += start.elapsed().as_nanos() as u64;
            self.timed += 1;
        }
    }

    pub(crate) fn add(&mut self, other: Self) {
        self.calls += other.calls;
        self.timed += other.timed;
        self.ns += other.ns;
    }
}

#[derive(Default)]
pub(crate) struct SchedulerStats {
    pub turns: u64,
    pub dma_attempts: u64,
    pub dma_grants: u64,
    pub gte_scalar: u64,
    pub gte_inline: u64,
    pub inline_ticks: u64,
    pub deadline_exit: u64,
    pub cop2_exit: u64,
    pub memory_exit: u64,
    pub other_exit: u64,
    pub fetch_or_irq_exit: u64,
    pub period_attempts: u64,
    pub period_hits: u64,
    pub period_ticks: u64,
    pub counted_attempts: u64,
    pub counted_hits: u64,
    pub counted_ticks: u64,
    pub mmio: [u64; 8],
}

impl SchedulerStats {
    pub(crate) fn add(&mut self, other: Self) {
        self.turns += other.turns;
        self.dma_attempts += other.dma_attempts;
        self.dma_grants += other.dma_grants;
        self.gte_scalar += other.gte_scalar;
        self.gte_inline += other.gte_inline;
        self.inline_ticks += other.inline_ticks;
        self.deadline_exit += other.deadline_exit;
        self.cop2_exit += other.cop2_exit;
        self.memory_exit += other.memory_exit;
        self.other_exit += other.other_exit;
        self.fetch_or_irq_exit += other.fetch_or_irq_exit;
        self.period_attempts += other.period_attempts;
        self.period_hits += other.period_hits;
        self.period_ticks += other.period_ticks;
        self.counted_attempts += other.counted_attempts;
        self.counted_hits += other.counted_hits;
        self.counted_ticks += other.counted_ticks;
        self.add_mmio(other.mmio);
    }

    fn add_mmio(&mut self, counts: [u64; 8]) {
        for (sum, count) in self.mmio.iter_mut().zip(counts) {
            *sum += count;
        }
    }

    fn burst(&mut self, stats: cpu_r3000a::BurstStats, complete: bool, word: Option<u32>) {
        self.gte_inline += u64::from(stats.interlocks);
        self.inline_ticks += u64::from(stats.gte_wait_ticks);
        self.period_attempts += u64::from(stats.period_attempts);
        self.period_hits += u64::from(stats.period_hits);
        self.period_ticks += u64::from(stats.period_ticks);
        self.counted_attempts += u64::from(stats.counted_attempts);
        self.counted_hits += u64::from(stats.counted_hits);
        self.counted_ticks += u64::from(stats.counted_ticks);
        match word.map(|w| w >> 26) {
            _ if complete => self.deadline_exit += 1,
            Some(0x12 | 0x32 | 0x3a) => self.cop2_exit += 1,
            Some(0x20..=0x26 | 0x28..=0x2b | 0x2e) => self.memory_exit += 1,
            Some(_) => self.other_exit += 1,
            None => self.fetch_or_irq_exit += 1,
        }
    }
}

#[derive(Default)]
pub(crate) struct CpuWork {
    pub scheduler: SchedulerStats,
    pub ordinary: u64,
    pub ram_wait_ticks: u64,
    pub scalar_retired: u64,
    pub exceptions: u64,
    pub dma_steps: u64,
    /// DMA service turns avoided by grouping adjacent one-tick writes.
    pub dma_grouped_steps: u64,
    pub gte_wait_ticks: u64,
    pub plain: SampledTime,
    pub scalar: SampledTime,
    until_sample: u32,
    seed: u32,
}

impl CpuWork {
    pub(crate) fn seed_samples(&mut self, field: u64) {
        self.seed = (field as u32).wrapping_mul(0x9e37_79b9);
        self.until_sample = self.seed >> 24;
    }

    // Jitter the interval so a repeating DMA/CPU sequence cannot phase-lock
    // to a fixed sample stride. The untraced executor compiles this out.
    fn sample_turn(&mut self) -> bool {
        if self.until_sample != 0 {
            self.until_sample -= 1;
            return false;
        }
        self.seed = self.seed.wrapping_mul(1664525).wrapping_add(1013904223);
        self.until_sample = self.seed >> 23;
        true
    }
}

pub struct Machine {
    pub(crate) cpu: Cpu,
    pub(crate) gte: gte::GtePort,
    pub(crate) bus: Ps1Bus,
    boot: Boot,
    pub(crate) identity: [u8; 20],
    /// Subticks of field time not yet paid out as 44.1 kHz audio frames.
    audio_remainder: u64,
    audio_frames: usize,
    /// The mode of the field last run, and the size of its picture. A field
    /// whose display range is empty keeps the previous size and shows black.
    field: Video,
    size: (usize, usize),
    blank: bool,
    pub(crate) overrun: u64,
    halted: Option<Halt>,
}

impl Machine {
    pub fn load(source: &mut impl ReadAt) -> Result<Self, LoadError> {
        let image = Executable::load(source)?;
        let mut bus = Ps1Bus::new().ok_or(LoadError::Allocation)?;
        let cpu = image.start(bus.ram_mut());
        let identity = image.identity();
        Ok(Self::with(cpu, bus, Boot::Executable(image), identity))
    }

    /// Starts at the reset vector of a firmware ROM, which the machine keeps
    /// for reset. Which images a session may use is the caller's policy.
    pub fn boot(firmware: Firmware) -> Result<Self, LoadError> {
        let mut bus = Ps1Bus::new().ok_or(LoadError::Allocation)?;
        let region = match firmware.known().map(|image| image.kind) {
            Some(Kind::Sony(region)) => Some(region),
            _ => None,
        };
        let identity = firmware.sha1();
        bus.install_bios(firmware.rom, region == Some(Region::Europe));
        Ok(Self::with(
            Cpu::power_on(),
            bus,
            Boot::Firmware(region),
            identity,
        ))
    }

    fn with(cpu: Cpu, mut bus: Ps1Bus, boot: Boot, identity: [u8; 20]) -> Self {
        let field = bus.io.timing.field().video;
        Self {
            cpu,
            gte: gte::GtePort::default(),
            bus,
            boot,
            identity,
            audio_remainder: 0,
            audio_frames: 0,
            field,
            size: (WIDTH, HEIGHT),
            blank: false,
            overrun: 0,
            halted: None,
        }
    }

    pub fn reset(&mut self) {
        self.bus.reset();
        self.gte = gte::GtePort::default();
        self.cpu = match &self.boot {
            Boot::Executable(image) => image.start(self.bus.ram_mut()),
            Boot::Firmware(_) => Cpu::power_on(),
        };
        self.audio_remainder = 0;
        self.audio_frames = 0;
        self.field = self.bus.io.timing.field().video;
        self.size = (WIDTH, HEIGHT);
        self.blank = false;
        self.overrun = 0;
        self.halted = None;
    }

    pub(crate) fn advance_time(&mut self, elapsed: u32) {
        self.gte.advance(elapsed);
        self.advance_peripherals(elapsed);
    }

    fn advance_peripherals(&mut self, elapsed: u32) {
        let edge = if self.field.double() {
            self.bus.io.timing.drawing_field_edge(elapsed)
        } else {
            None
        };
        let peripherals = self.bus.io.advance(elapsed);
        let graphics = if let Some((before, odd)) = edge {
            // A queued primitive can start on the very tick VBlank rises.
            self.bus.advance_gpu(before).and_then(|()| {
                self.bus.gpu.set_field(Some(odd));
                self.bus.advance_gpu(elapsed - before)
            })
        } else {
            self.bus.advance_gpu(elapsed)
        };
        if peripherals.and(graphics).is_err() {
            self.halted = Some(Halt::Unsupported {
                pc: self.cpu.pc(),
                access: None,
            });
        }
    }

    #[cfg(test)]
    pub(crate) fn step_devices(&mut self) -> u64 {
        let work = &mut CpuWork::default();
        if !self.gte.retry_pending()
            && let Some(cost) = self.try_dma::<false>(work, 1)
        {
            return cost;
        }
        self.step_counted::<false>(work, None)
    }

    fn try_dma<const COUNT: bool>(&mut self, work: &mut CpuWork, left: u32) -> Option<u64> {
        match self.bus.step_dma_until(left) {
            Ok(Some(service)) => {
                if COUNT {
                    work.scheduler.dma_grants += 1;
                    work.dma_steps += u64::from(service.steps);
                    work.dma_grouped_steps += u64::from(service.steps - 1);
                }
                Some(u64::from(service.ticks))
            }
            Err(_) => {
                self.halted = Some(Halt::Unsupported {
                    pc: self.cpu.pc(),
                    access: None,
                });
                Some(1)
            }
            Ok(None) => None,
        }
    }

    fn step_counted<const COUNT: bool>(&mut self, work: &mut CpuWork, fetched: Option<u32>) -> u64 {
        let pc = self.cpu.pc();
        // A blocked read/command has not retired or touched its destination.
        // Resume it before arbitrating DMA or sampling a *new* IRQ boundary.
        let (step, wait) = if let Some(step) = self.gte.resume(&mut self.cpu, &mut self.bus) {
            (step, 0)
        } else {
            self.cpu.set_external_irq(self.bus.io.timing.irq_level());
            // Only the no-DMA, no-retry path may reuse an ordinary RAM/ROM
            // fetch. Every other outcome drops it at the end of this step.
            self.cpu
                .step_after_plain_timed(&mut self.bus, &mut self.gte, fetched)
        };
        if COUNT {
            work.ram_wait_ticks += u64::from(wait);
            work.scalar_retired += u64::from(matches!(step, Step::Retired));
            work.exceptions += u64::from(matches!(step, Step::Exception(_)));
        }
        match step {
            Step::Retired | Step::Exception(0) => {}
            Step::Exception(_) if self.bus.has_bios() => {}
            Step::Exception(code) => self.halted = Some(Halt::Exception { pc, code }),
            Step::Unsupported => {
                let wait = self.gte.requested_wait();
                if wait != 0 {
                    // This is only the hold. Charge the ordinary instruction
                    // tick once, when the CPU actually performs the access.
                    if COUNT {
                        work.scheduler.gte_scalar += 1;
                        work.gte_wait_ticks += u64::from(wait);
                    }
                    return u64::from(wait);
                }
                let access = self.bus.take_refused();
                self.halted = Some(Halt::Unsupported { pc, access });
            }
        }
        1 + u64::from(wait)
    }

    pub fn run_frame(&mut self) -> Option<Halt> {
        let mut left = self.begin_field()?;
        self.run_budget(&mut left);
        self.halted
    }

    pub(crate) fn begin_field(&mut self) -> Option<u64> {
        // A mode change takes effect at a field start, so the field about to
        // run fixes this frame's picture and audio.
        let timing::Field {
            video,
            subticks,
            height,
            long,
        } = self.bus.io.timing.field();
        self.bus.gpu.set_field(video.display_field(long));
        let total = subticks + self.audio_remainder;
        self.audio_frames = (total / AUDIO_FRAME) as usize;
        self.audio_remainder = total % AUDIO_FRAME;
        let width = video.width();
        self.field = video;
        self.blank = width == 0 || height == 0;
        if !self.blank {
            self.size = (width, height);
        }
        if self.halted.is_some() {
            return None;
        }
        let budget = u64::from(self.bus.io.timing.ticks_to_field_end());
        let carried = self.overrun.min(budget);
        self.overrun -= carried;
        self.advance_time(carried as u32);
        Some(budget - carried)
    }

    pub(crate) fn before_disc_io(&mut self) -> bool {
        self.bus.gpu.frontend_boundary().is_ok()
    }

    pub(crate) fn run_budget(&mut self, left: &mut u64) -> Option<u32> {
        self.run_counted::<false>(left, &mut CpuWork::default())
    }

    pub(crate) fn run_counted<const COUNT: bool>(
        &mut self,
        left: &mut u64,
        work: &mut CpuWork,
    ) -> Option<u32> {
        if COUNT {
            self.bus.mmio_counts = Some([0; 8]);
        }
        self.bus.io.begin_run();
        let request = self.execute_budget::<COUNT>(left, work);
        self.bus.io.end_run();
        if COUNT {
            work.scheduler
                .add_mmio(self.bus.mmio_counts.take().unwrap());
        }
        request
    }

    fn execute_budget<const COUNT: bool>(
        &mut self,
        left: &mut u64,
        work: &mut CpuWork,
    ) -> Option<u32> {
        // A read-only loop can straddle a peripheral deadline. A scalar
        // fallback interrupts it, so interpret until the next full burst.
        let mut probe_period = true;
        while *left != 0 && self.halted.is_none() {
            if let Some(request) = self.bus.io.cdrom.sector_request() {
                return Some(request);
            }

            if COUNT {
                work.scheduler.turns += 1;
            }
            let sample = COUNT && work.sample_turn();
            // A blocked GTE access resumes before even consuming the CPU
            // turn between DMA units.
            let retry = self.gte.retry_pending();
            let mut single = retry;
            if !retry && self.bus.io.dma_armed() {
                if COUNT {
                    work.scheduler.dma_attempts += 1;
                }
                // The mandatory CPU turn between DMA units consumes the
                // grant without polling endpoints or calculating a deadline.
                let granted = self.bus.io.take_cpu_turn();
                single = granted && !self.bus.io.sole_channel_waiting();
                let start = sample.then(std::time::Instant::now);
                if !granted && let Some(cost) = self.try_dma::<COUNT>(work, *left as u32) {
                    if COUNT {
                        work.scalar.record(start);
                    }
                    self.charge(left, cost);
                    continue;
                }
            }
            let budget = if single {
                1
            } else {
                self.bus
                    .io
                    .idle_budget()
                    .min(self.bus.gpu.ticks_to_event())
                    .min(*left as u32)
            };
            let mut fetched = None;
            if budget > 1 {
                self.cpu.set_external_irq(self.bus.io.timing.irq_level());
                let start = sample.then(std::time::Instant::now);
                // The GTE runs on its own instruction clock within the burst.
                let mut stats = cpu_r3000a::BurstStats::default();
                let (ran, word) = self.cpu.run_with_cop2_probe::<COUNT>(
                    &mut self.bus,
                    budget,
                    &mut self.gte,
                    probe_period,
                    &mut stats,
                );
                probe_period = ran == budget;
                fetched = word;
                if COUNT {
                    work.plain.record(start);
                    work.ordinary += u64::from(ran - stats.ram_wait_ticks - stats.gte_wait_ticks);
                    work.ram_wait_ticks += u64::from(stats.ram_wait_ticks);
                    work.gte_wait_ticks += u64::from(stats.gte_wait_ticks);
                    work.scheduler.burst(stats, ran == budget, word);
                }
                *left -= u64::from(ran);
                if ran == budget {
                    // Deliver coincident events in scalar order at the deadline.
                    self.advance_peripherals(ran - 1);
                    self.advance_peripherals(1);
                    continue;
                }
                if ran != 0 {
                    // The next instruction needs a scalar step, and we stopped
                    // strictly before the earliest device or field deadline.
                    self.advance_peripherals(ran);
                    if self.halted.is_some() {
                        break;
                    }
                }
            }
            let start = sample.then(std::time::Instant::now);
            // No deadline passed. Register projections have no side
            // effects, so arbitration is still valid for this tick.
            let cost = self.step_counted::<COUNT>(work, fetched);
            if COUNT {
                work.scalar.record(start);
            }
            self.charge(left, cost);
        }
        #[cfg(feature = "gpu-timing")]
        let finished = self.bus.gpu.finish_field_draws();
        #[cfg(not(feature = "gpu-timing"))]
        let finished = self.bus.gpu.frontend_boundary();
        if finished.is_err() && self.halted.is_none() {
            self.halted = Some(Halt::Unsupported {
                pc: self.cpu.pc(),
                access: None,
            });
        }
        None
    }

    fn charge(&mut self, left: &mut u64, cost: u64) {
        let elapsed = (*left).min(cost);
        self.advance_time(elapsed as u32);
        self.overrun = cost - elapsed;
        *left -= elapsed;
    }

    pub fn firmware_region(&self) -> Option<Region> {
        match self.boot {
            Boot::Firmware(region) => region,
            Boot::Executable(_) => None,
        }
    }

    pub fn audio_frames(&self) -> usize {
        self.audio_frames
    }
    pub fn ram(&self) -> &[u8] {
        self.bus.ram()
    }
    pub fn ram_mut(&mut self) -> &mut [u8] {
        self.bus.ram_mut()
    }
    pub fn ram_ptr(&mut self) -> *mut u8 {
        self.bus.ram_ptr()
    }
    /// Memory card 1's [`CARD_SIZE`]-byte image, for the frontend to load
    /// and persist between frames. Allocated once at load; it keeps its
    /// address and contents across reset.
    pub fn card_ptr(&mut self) -> *mut u8 {
        self.bus.io.sio.card_ptr()
    }
    /// Packs the picture of the field last run into `out`, with a pitch of
    /// its width, and returns its size and rate.
    #[cfg(any(test, feature = "reference"))]
    pub fn scanout(&self, out: &mut [u32; MAX_PIXELS]) -> Picture {
        let (width, height) = self.size;
        let pixels = &mut out[..width * height];
        if self.blank {
            pixels.fill(0);
        } else {
            self.bus.gpu.scanout(self.field, width, pixels);
        }
        self.picture()
    }

    pub(crate) fn set_renderer(&mut self, renderer: Box<dyn gpu_hal::raster::Rasterizer>) {
        self.bus.gpu.set_renderer(renderer);
    }

    #[cfg(feature = "gpu-timing")]
    pub(crate) fn take_timing_waits(&mut self) -> [u64; crate::devices::gpu::WAIT_COUNTERS] {
        self.bus.gpu.take_timing_waits()
    }

    pub(crate) fn take_ordered_prepare_ns(&mut self) -> u64 {
        self.bus.gpu.take_ordered_prepare_ns()
    }

    pub(crate) fn triangle_setup_timer(&mut self) -> &mut Option<u64> {
        self.bus.gpu.triangle_setup_timer()
    }

    pub(crate) fn gpu_status(&self) -> u32 {
        self.bus.gpu.status()
    }

    pub(crate) fn checkpoint_vram(&mut self) -> bool {
        self.bus.gpu.checkpoint_vram().is_ok()
    }

    pub(crate) fn scanout_source(&mut self) -> (&[u16], [u32; 4]) {
        self.checkpoint_vram();
        self.bus.gpu.scanout_source(self.field, self.blank)
    }

    pub(crate) fn scanout_staging(&mut self) -> (&[u16], [u32; 4], &mut gpu_hal::raster::Batch) {
        let (_, display) = self.bus.gpu.scanout_source(self.field, self.blank);
        let (vram, uploads) = self.bus.gpu.scanout_staging();
        (vram, display, uploads)
    }

    pub fn picture(&self) -> Picture {
        Picture {
            width: self.size.0,
            height: self.size.1,
            field_rate: self.field.field_rate(),
        }
    }
    /// Connects a digital pad to `port` (0 or 1) with the `pressed` buttons,
    /// or disconnects it with `None`. Buttons use the PS1 switch layout,
    /// bit set when pressed: Select, L3, R3, Start, Up, Right, Down, Left,
    /// L2, R2, L1, R1, Triangle, Circle, Cross, Square from bit 0.
    pub fn set_pad(&mut self, port: usize, pressed: Option<u16>) {
        self.bus.io.sio.set_pad(port, pressed);
    }

    /// Plugs `controller` into `port` (0 or 1) at its power-on state, or
    /// unplugs the port with `None`. Plugging the same model in again keeps
    /// its mode, motors and input.
    pub fn set_controller(&mut self, port: usize, controller: Option<Controller>) {
        self.bus.io.sio.set_controller(port, controller);
    }

    /// Sets the buttons of the controller in `port`, in the [`set_pad`]
    /// layout, and its stick bytes: right X, right Y, left X, left Y, with
    /// `00h` left or up, `80h` centered and `FFh` right or down. A digital
    /// pad ignores the sticks, and in digital mode L3 and R3 too.
    ///
    /// [`set_pad`]: Self::set_pad
    pub fn set_input(&mut self, port: usize, buttons: u16, sticks: [u8; 4]) {
        self.bus.io.sio.set_input(port, buttons, sticks);
    }

    /// What the motors of the controller in `port` are doing.
    pub fn rumble(&self, port: usize) -> Rumble {
        self.bus.io.sio.rumble(port)
    }

    /// The guest program counter: where the next instruction is fetched.
    pub fn pc(&self) -> u32 {
        self.cpu.pc()
    }

    pub fn halt(&self) -> Option<Halt> {
        self.halted
    }
}

emu_common::state_enum!(Halt, 0 => Exception {pc,code}, 1 => Unsupported {pc,access});

impl Default for Halt {
    fn default() -> Self {
        Self::Exception { pc: 0, code: 0 }
    }
}

emu_common::state_fields!(
    Machine,
    cpu, gte, bus, audio_remainder, audio_frames, field, size, blank, overrun, halted; |s| s.valid_state()
);

impl Machine {
    fn valid_state(&self) -> bool {
        self.audio_remainder < AUDIO_FRAME
            && self.audio_frames <= MAX_AUDIO_FRAMES
            && (1..=MAX_WIDTH).contains(&self.size.0)
            && (1..=MAX_HEIGHT).contains(&self.size.1)
    }
}
