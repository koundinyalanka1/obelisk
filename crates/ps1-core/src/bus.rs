use cpu_r3000a::{Bus, BusFault, Width};
use emu_common::PageRam;

use crate::dma::{Dma, Register as DmaRegister};
use crate::gpu::Gpu;
use crate::timing::{Register, Timing};
use crate::{PIXELS, RAM_SIZE};

#[cfg(test)]
mod tests;

const SCRATCH_BASE: u32 = 0x1f80_0000;
const SCRATCH_SIZE: usize = 1024;
const GP0: u32 = 0x1f80_1810;
const GP1: u32 = 0x1f80_1814;

enum Target {
    Ram(usize),
    Scratch(usize),
    Gp0,
    Gp1,
    Dma(DmaRegister),
    Timing(Register),
}

fn bytes(width: Width) -> usize {
    match width {
        Width::Byte => 1,
        Width::Half => 2,
        Width::Word => 4,
    }
}

fn width_mask(len: usize) -> u32 {
    u32::MAX >> ((4 - len) * 8)
}

fn decode(addr: u32, len: usize) -> Result<Target, BusFault> {
    if addr & (len as u32 - 1) != 0 {
        return Err(BusFault::Unsupported);
    }
    let segment = addr >> 29;
    if !matches!(segment, 0 | 4 | 5) {
        return Err(if (0xfffe_0130..=0xfffe_0133).contains(&addr) {
            BusFault::Unsupported
        } else {
            BusFault::Unmapped
        });
    }
    match addr & 0x1fff_ffff {
        p @ 0..=0x007f_ffff => Ok(Target::Ram(p as usize & (RAM_SIZE - 1))),
        p @ SCRATCH_BASE..=0x1f80_03ff if segment != 5 => {
            Ok(Target::Scratch((p - SCRATCH_BASE) as usize))
        }
        GP0 if len == 4 => Ok(Target::Gp0),
        GP1 if len == 4 => Ok(Target::Gp1),
        p @ 0x1f80_1080..=0x1f80_10ff => DmaRegister::decode(p & !3)
            .map(Target::Dma)
            .ok_or(BusFault::Unsupported),
        p @ 0x1f80_1000..=0x1f80_3fff if len == 2 || len == 4 => Register::decode(p)
            .map(Target::Timing)
            .ok_or(BusFault::Unsupported),
        0x1f80_1000..=0x1f80_3fff | 0x1fc0_0000..=0x1fc7_ffff => Err(BusFault::Unsupported),
        _ => Err(BusFault::Unmapped),
    }
}

fn read_le(data: &[u8], offset: usize, len: usize) -> Result<u32, BusFault> {
    let src = data.get(offset..offset + len).ok_or(BusFault::Unmapped)?;
    let mut word = [0; 4];
    word[..len].copy_from_slice(src);
    Ok(u32::from_le_bytes(word))
}

pub(crate) struct Ps1Bus {
    ram: PageRam,
    scratch: [u8; SCRATCH_SIZE],
    gpu: Gpu,
    dma: Dma,
    extra_ticks: u32,
    pub(super) timing: Timing,
}

impl Ps1Bus {
    pub(crate) fn new() -> Option<Self> {
        Some(Self {
            ram: PageRam::new(RAM_SIZE)?,
            scratch: [0; SCRATCH_SIZE],
            gpu: Gpu::new()?,
            dma: Dma::new(),
            extra_ticks: 0,
            timing: Timing::new(),
        })
    }

    pub(crate) fn ram(&self) -> &[u8] {
        self.ram.as_slice()
    }
    pub(crate) fn ram_mut(&mut self) -> &mut [u8] {
        self.ram.as_mut_slice()
    }
    pub(crate) fn ram_ptr(&mut self) -> *mut u8 {
        self.ram.as_mut_ptr()
    }

    pub(crate) fn reset(&mut self) {
        self.ram_mut().fill(0);
        self.scratch.fill(0);
        self.gpu.reset();
        self.dma = Dma::new();
        self.extra_ticks = 0;
        self.timing = Timing::new();
    }

    pub(crate) fn scanout(&self, out: &mut [u32; PIXELS]) {
        self.gpu.scanout(out);
    }
    pub(crate) fn take_extra_ticks(&mut self) -> u32 {
        core::mem::take(&mut self.extra_ticks)
    }

    fn latch_dma_irq(&mut self) {
        if self.dma.take_irq_edge() {
            self.timing.dma_irq();
        }
    }

    pub(super) fn step_dma(&mut self) -> Result<Option<u32>, BusFault> {
        if !self.dma.armed() {
            return Ok(None);
        }
        let ticks = self.dma.step(self.ram.as_mut_slice(), &mut self.gpu)?;
        self.latch_dma_irq();
        Ok(ticks)
    }

    fn write_dma(&mut self, reg: DmaRegister, value: u32, mask: u32) {
        self.dma.write(reg, value, mask);
        self.latch_dma_irq();
    }

    fn memory_mut(&mut self, target: Target, len: usize) -> Result<&mut [u8], BusFault> {
        let (memory, offset) = match target {
            Target::Ram(offset) => (self.ram_mut(), offset),
            Target::Scratch(offset) => (self.scratch.as_mut_slice(), offset),
            _ => return Err(BusFault::Unsupported),
        };
        memory
            .get_mut(offset..offset + len)
            .ok_or(BusFault::Unmapped)
    }
}

impl Bus for Ps1Bus {
    fn fetch32(&mut self, addr: u32) -> Result<u32, BusFault> {
        match decode(addr, 4)? {
            Target::Ram(0xa0 | 0xb0 | 0xc0) => Err(BusFault::Unsupported),
            Target::Ram(offset) => read_le(self.ram(), offset, 4),
            Target::Scratch(_) => Err(BusFault::Unmapped),
            _ => Err(BusFault::Unsupported),
        }
    }

    fn read(&mut self, addr: u32, width: Width) -> Result<u32, BusFault> {
        let len = bytes(width);
        match decode(addr, len)? {
            Target::Ram(offset) => read_le(self.ram(), offset, len),
            Target::Scratch(offset) => read_le(&self.scratch, offset, len),
            Target::Gp0 => self.gpu.read_gp0(),
            Target::Gp1 => Ok(self.gpu.status_at(self.timing.visible_odd())),
            Target::Dma(reg) => Ok((self.dma.read(reg) >> ((addr & 3) * 8)) & width_mask(len)),
            Target::Timing(reg) => Ok(u32::from(self.timing.read(reg))),
        }
    }

    fn write(&mut self, addr: u32, width: Width, value: u32) -> Result<(), BusFault> {
        let len = bytes(width);
        match decode(addr, len)? {
            Target::Gp0 => {
                let work = self.gpu.write_gp0(value)?;
                self.extra_ticks = self.extra_ticks.saturating_add(work);
            }
            Target::Gp1 => self.gpu.write_gp1(value)?,
            Target::Dma(reg) => {
                let shift = (addr & 3) * 8;
                self.write_dma(reg, value << shift, width_mask(len) << shift);
            }
            Target::Timing(reg) => self.timing.write(reg, value as u16),
            target => self
                .memory_mut(target, len)?
                .copy_from_slice(&value.to_le_bytes()[..len]),
        }
        Ok(())
    }

    fn write_masked32(&mut self, aligned: u32, value: u32, lanes: u8) -> Result<(), BusFault> {
        if lanes & !0x0f != 0 {
            return Err(BusFault::Unsupported);
        }
        if lanes == 0x0f {
            return self.write(aligned, Width::Word, value);
        }
        let target = decode(aligned, 4)?;
        if let Target::Dma(reg) = target {
            let mask = u32::from_le_bytes(core::array::from_fn(|i| {
                if lanes & (1 << i) != 0 { 255 } else { 0 }
            }));
            self.write_dma(reg, value, mask);
            return Ok(());
        }
        let dst = self.memory_mut(target, 4)?;
        for (i, byte) in value.to_le_bytes().into_iter().enumerate() {
            if lanes & (1 << i) != 0 {
                dst[i] = byte;
            }
        }
        Ok(())
    }
}
