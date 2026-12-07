use cpu_r3000a::{Cpu, Step};
use emu_common::FrameClock;
use obelisk_media::ReadAt;

use bus::Ps1Bus;
use exe::Executable;

mod bus;
mod dma;
mod exe;
mod gpu;
mod gte;
mod irq;
mod raster;
mod timers;
mod timing;

#[cfg(test)]
mod tests;

pub use exe::LoadError;
pub use raster::{FIELD_RATE_DEN, FIELD_RATE_NUM};

pub const WIDTH: usize = 256;
pub const HEIGHT: usize = 240;
pub const PIXELS: usize = WIDTH * HEIGHT;
pub const RAM_SIZE: usize = 2 * 1024 * 1024;
pub const FRAME_RATE: f64 = FIELD_RATE_NUM as f64 / FIELD_RATE_DEN as f64;
pub const AUDIO_HZ: u32 = 44_100;
pub const MAX_AUDIO_FRAMES: usize =
    (AUDIO_HZ as u64 * FIELD_RATE_DEN as u64).div_ceil(FIELD_RATE_NUM as u64) as usize;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Halt {
    Exception { pc: u32, code: u8 },
    Unsupported { pc: u32 },
}

pub struct Machine {
    cpu: Cpu,
    gte: gte::GtePort,
    bus: Ps1Bus,
    image: Executable,
    audio_clock: FrameClock,
    audio_frames: usize,
    overrun: u64,
    halted: Option<Halt>,
}

impl Machine {
    pub fn load(source: &mut impl ReadAt) -> Result<Self, LoadError> {
        let image = Executable::load(source)?;
        let mut bus = Ps1Bus::new().ok_or(LoadError::Allocation)?;
        let cpu = image.start(bus.ram_mut());
        let audio_clock = FrameClock::new(AUDIO_HZ, FIELD_RATE_NUM, FIELD_RATE_DEN)
            .expect("valid NTSC field timing");
        Ok(Self {
            cpu,
            gte: gte::GtePort::default(),
            bus,
            image,
            audio_clock,
            audio_frames: 0,
            overrun: 0,
            halted: None,
        })
    }

    pub fn reset(&mut self) {
        self.bus.reset();
        self.gte = gte::GtePort::default();
        self.cpu = self.image.start(self.bus.ram_mut());
        self.audio_clock.reset();
        self.audio_frames = 0;
        self.overrun = 0;
        self.halted = None;
    }

    fn advance_time(&mut self, elapsed: u32) {
        self.bus.timing.advance(elapsed);
        self.gte.advance(elapsed);
    }

    fn step_devices(&mut self) -> u64 {
        let pc = self.cpu.pc();
        // A blocked read/command has not retired or touched its destination.
        // Resume it before arbitrating DMA or sampling a *new* IRQ boundary.
        let step = if let Some(step) = self.gte.resume(&mut self.cpu, &mut self.bus) {
            step
        } else {
            match self.bus.step_dma() {
                Ok(Some(ticks)) => return u64::from(ticks),
                Err(_) => {
                    self.halted = Some(Halt::Unsupported { pc });
                    return 1;
                }
                Ok(None) => {}
            }
            self.cpu.set_external_irq(self.bus.timing.irq_level());
            self.cpu.step_with_cop2(&mut self.bus, &mut self.gte)
        };
        match step {
            Step::Retired | Step::Exception(0) => {}
            Step::Exception(code) => self.halted = Some(Halt::Exception { pc, code }),
            Step::Unsupported => {
                let wait = self.gte.requested_wait();
                if wait != 0 {
                    // This is only the hold. Charge the ordinary instruction
                    // tick once, when the CPU actually performs the access.
                    return u64::from(wait);
                }
                self.halted = Some(Halt::Unsupported { pc });
            }
        }
        1 + u64::from(self.bus.take_extra_ticks())
    }

    pub fn run_frame(&mut self) -> Option<Halt> {
        self.audio_frames = self.audio_clock.next_budget() as usize;
        if self.halted.is_some() {
            return None;
        }
        let budget = u64::from(self.bus.timing.ticks_to_field_end());
        let carried = self.overrun.min(budget);
        self.overrun -= carried;
        self.advance_time(carried as u32);
        let mut left = budget - carried;
        while left != 0 {
            let cost = self.step_devices();
            let elapsed = left.min(cost);
            self.advance_time(elapsed as u32);
            self.overrun = cost - elapsed;
            left -= elapsed;
            if self.halted.is_some() {
                break;
            }
        }
        self.halted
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
    pub fn scanout(&self, out: &mut [u32; PIXELS]) {
        self.bus.scanout(out);
    }
    pub fn halt(&self) -> Option<Halt> {
        self.halted
    }
}
