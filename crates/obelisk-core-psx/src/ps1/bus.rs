use cpu_r3000a::{Bus, BusFault, Width};
use emu_common::PageRam;

use crate::devices::cdrom::Tray;
use crate::devices::gpu::Gpu;
use crate::devices::iop::{IopDevices, Register, bytes, width_mask};
use crate::devices::raster::Video;
use crate::ps1::RAM_SIZE;

#[cfg(test)]
mod display_tests;
#[cfg(test)]
mod dma_tests;
#[cfg(test)]
mod tests;

// PSX-SPX CPU specifications, multiply scheduling example: a main RAM
// read takes six cycles. The CPU already charges the issue tick.
const RAM_LOAD_WAIT: u32 = 6 - 1;
pub(crate) const SCRATCH_BASE: u32 = 0x1f80_0000;
pub(crate) const SCRATCH_SIZE: usize = 1024;
const GP0: u32 = 0x1f80_1810;
const GP1: u32 = 0x1f80_1814;
const BIOS_BASE: u32 = 0x1fc0_0000;
const CACHE_CONTROL: u32 = 0xfffe_0130;
/// DEV0 (expansion 1) with its 512 KiB window.
const DEV0: core::ops::RangeInclusive<u32> = 0x1f00_0000..=0x1f07_ffff;
const POST: u32 = 0x1f80_2041;

/// Memory control (psx-spx): two base addresses, six delay/size registers
/// and COM_DELAY, then DRAM_CTRL, at the values the BIOS writes.
const CONTROL_BASE: u32 = 0x1f80_1000;
const DRAM_CTRL: u32 = 0x1f80_1060;
const CONTROL_RESET: [u32; 9] = [
    0x1f00_0000,
    0x1f80_2000,
    0x0013_243f,
    0x0000_3022,
    0x0013_243f,
    0x2009_31e1,
    0x0002_0843,
    0x0007_0777,
    0x0003_1125,
];
const DRAM_RESET: u32 = 0x0000_0b88;
/// Cache control after the BIOS: scratchpad (bits 3 and 7) and code cache
/// (bit 11) enabled. A direct-boot program starts here.
const CACHE_AFTER_BIOS: u32 = 0x0001_e988;
const SCRATCH_ENABLE: u32 = (1 << 3) | (1 << 7);
const CODE_CACHE: u32 = 1 << 11;

/// A bus access the model refused, recorded for the halt report.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Access {
    Fetch(u32),
    Read { addr: u32, bytes: u8 },
    Write { addr: u32, bytes: u8, value: u32 },
}

enum Target {
    Ram(usize),
    Scratch(usize),
    Bios(usize),
    Dev0,
    Dev8,
    Post,
    Control(usize),
    Dram,
    CacheControl,
    TimerPadding,
    Device(u32),
    Gp0,
    Gp1,
}

/// The /RAS0 bank size DRAM_CTRL selects, if the model supports it: 2, 4
/// or 8 MiB over the 2 MiB of RAM, which then repeats. A 1 MiB bank or an
/// enabled /RAS1 bank is refused: a retail console has no chips there.
fn ram_window(dram: u32) -> Option<u32> {
    if dram & (1 << 10) != 0 {
        return None;
    }
    let size = (1 << 20) << ((((dram >> 9) & 1) << 1) | ((dram >> 11) & 1));
    (size >= RAM_SIZE as u32).then_some(size)
}

#[inline]
fn read_le(data: &[u8], offset: usize, len: usize) -> Result<u32, BusFault> {
    match data.get(offset..offset + len) {
        Some([a, b, c, d]) => Ok(u32::from_le_bytes([*a, *b, *c, *d])),
        Some([a, b]) => Ok(u32::from(u16::from_le_bytes([*a, *b]))),
        Some([a]) => Ok(u32::from(*a)),
        _ => Err(BusFault::Unmapped),
    }
}

pub(crate) struct Ps1Bus {
    ram: PageRam<RAM_SIZE>,
    scratch: Box<[u8; SCRATCH_SIZE]>,
    /// The firmware ROM of a firmware boot; a direct boot has none.
    bios: Option<Box<[u8]>>,
    reset_video: Video,
    control: [u32; 9],
    dram: u32,
    /// Bytes of physical address space DRAM_CTRL maps to RAM.
    ram_window: u32,
    cache_control: u32,
    /// The last value written to the POST port.
    post: u8,
    refused: Option<Access>,
    // Trace only. Never included in a checkpoint.
    pub(super) mmio_counts: Option<[u64; 8]>,
    pub(crate) io: IopDevices,
    pub(super) gpu: Gpu,
}

impl Ps1Bus {
    pub(crate) fn new() -> Option<Self> {
        Some(Self {
            ram: PageRam::<RAM_SIZE>::new()?,
            scratch: Box::new([0; SCRATCH_SIZE]),
            bios: None,
            reset_video: Video::RESET,
            control: CONTROL_RESET,
            dram: DRAM_RESET,
            ram_window: 8 << 20,
            cache_control: CACHE_AFTER_BIOS,
            post: 0,
            refused: None,
            mmio_counts: None,
            io: IopDevices::power_on(Tray::Open)?,
            gpu: Gpu::new()?,
        })
    }

    /// Installs a firmware ROM. Reset then starts with the cache control
    /// cleared, so the scratchpad stays off until the firmware enables it.
    pub(crate) fn install_bios(&mut self, rom: Box<[u8]>, pal: bool) {
        self.reset_video.mode = u8::from(pal) << 3;
        self.bios = Some(rom);
        self.reset();
    }

    pub(crate) fn has_bios(&self) -> bool {
        self.bios.is_some()
    }

    #[cfg(test)]
    pub(crate) fn post(&self) -> u8 {
        self.post
    }

    pub(crate) fn take_refused(&mut self) -> Option<Access> {
        self.refused.take()
    }

    #[inline]
    fn ram_offset(&self, addr: u32) -> Option<usize> {
        cpu_r3000a::direct_ram_offset::<{ RAM_SIZE as u32 }>(addr, self.ram_window)
    }

    #[inline]
    fn decode(&self, addr: u32, len: usize) -> Result<Target, BusFault> {
        if addr & (len as u32 - 1) != 0 {
            return Err(BusFault::Unsupported);
        }
        if let Some(offset) = self.ram_offset(addr) {
            return Ok(Target::Ram(offset));
        }
        self.decode_non_ram(addr, len)
    }

    fn decode_non_ram(&self, addr: u32, len: usize) -> Result<Target, BusFault> {
        let segment = addr >> 29;
        if !matches!(segment, 0 | 4 | 5) {
            return match addr {
                CACHE_CONTROL if len == 4 => Ok(Target::CacheControl),
                0xfffe_0000..=0xfffe_01ff => Err(BusFault::Unsupported),
                _ => Err(BusFault::Unmapped),
            };
        }
        match addr & 0x1fff_ffff {
            p @ SCRATCH_BASE..=0x1f80_03ff if segment != 5 => {
                if self.cache_control & SCRATCH_ENABLE == SCRATCH_ENABLE {
                    Ok(Target::Scratch((p - SCRATCH_BASE) as usize))
                } else {
                    Err(BusFault::Unsupported)
                }
            }
            p @ CONTROL_BASE..=0x1f80_1023 if len == 4 => {
                Ok(Target::Control(((p - CONTROL_BASE) >> 2) as usize))
            }
            DRAM_CTRL if len == 4 => Ok(Target::Dram),
            GP0 if len == 4 => Ok(Target::Gp0),
            GP1 if len == 4 => Ok(Target::Gp1),
            p @ 0x1f80_2000..=0x1f80_3fff => {
                let window = 1u32 << ((self.control[7] >> 16) & 31);
                if p - 0x1f80_2000 + len as u32 > window {
                    Err(BusFault::Unmapped)
                } else if p == POST && len == 1 {
                    Ok(Target::Post)
                } else if (p..p + len as u32).contains(&POST) {
                    Err(BusFault::Unsupported)
                } else {
                    Ok(Target::Dev8)
                }
            }
            // The three timers drive only the low half of COUNT, MODE and TARGET.
            // The rest of their 64-byte aperture is unlocked, including the final slot.
            p @ 0x1f80_1100..=0x1f80_113f
                if p >= 0x1f80_1130 || matches!(p & 15, 2..=3 | 6..=7 | 10..=15) =>
            {
                Ok(Target::TimerPadding)
            }
            0x1f80_1140..=0x1f80_17ff => Err(BusFault::Unmapped),
            p @ 0x1f80_1000..=0x1f80_1fff => Ok(Target::Device(p)),
            p if DEV0.contains(&p) => Ok(Target::Dev0),
            p @ BIOS_BASE..=0x1fc7_ffff if self.bios.is_some() => {
                Ok(Target::Bios((p - BIOS_BASE) as usize))
            }
            0x1f00_0000..=0x1f7f_ffff | 0x1fc0_0000..=0x1fc7_ffff => Err(BusFault::Unsupported),
            _ => Err(BusFault::Unmapped),
        }
    }

    fn write_control(&mut self, index: usize, value: u32) -> Result<(), BusFault> {
        match index {
            // Moving an expansion region is not modeled; the BIOS writes
            // the usual bases.
            0 | 1 if value & 0x00ff_ffff != CONTROL_RESET[index] & 0x00ff_ffff => {
                Err(BusFault::Unsupported)
            }
            0 | 1 => Ok(()),
            // Bits 21-23 read zero and bit 28 is a write-one-to-clear error
            // flag that the model never sets. Timings are not modeled.
            2..=7 => {
                self.control[index] = value & 0xef1f_ffff;
                Ok(())
            }
            8 => {
                self.control[8] = value & 0xffff;
                Ok(())
            }
            _ => Err(BusFault::Unsupported),
        }
    }

    pub(crate) fn ram(&self) -> &[u8] {
        self.ram.as_slice()
    }
    pub(crate) fn ram_mut(&mut self) -> &mut [u8] {
        self.ram.as_mut_slice()
    }
    pub(crate) fn scratch_ptr(&mut self) -> *mut u8 {
        self.scratch.as_mut_ptr()
    }
    pub(crate) fn ram_ptr(&mut self) -> *mut u8 {
        self.ram.as_mut_ptr()
    }
    pub(crate) fn reset(&mut self) {
        self.ram_mut().fill(0);
        self.scratch.fill(0);
        self.control = CONTROL_RESET;
        self.dram = DRAM_RESET;
        self.ram_window = 8 << 20;
        self.cache_control = if self.bios.is_some() {
            0
        } else {
            CACHE_AFTER_BIOS
        };
        self.post = 0;
        self.refused = None;
        self.io.reset(self.reset_video);
        self.gpu.reset(self.reset_video);
    }

    /// Advances the GPU, which draws alongside the CPU, by `ticks` of guest
    /// time, and latches an IRQ1 it raises.
    pub(crate) fn advance_gpu(&mut self, ticks: u32) -> Result<(), BusFault> {
        if self.gpu.busy() {
            self.gpu.advance(ticks)?;
            self.latch_gpu_irq();
        }
        Ok(())
    }

    /// Lets the GPU finish its queue at once and returns the ticks it took.
    #[cfg(test)]
    pub(crate) fn finish_gpu(&mut self) -> u32 {
        let spent = self.gpu.finish();
        self.latch_gpu_irq();
        spent
    }

    fn latch_gpu_irq(&mut self) {
        if self.gpu.take_irq_edge() {
            self.io.timing.gpu_irq();
        }
    }

    #[cfg(test)]
    pub(super) fn step_dma(&mut self) -> Result<Option<u32>, BusFault> {
        Ok(self.step_dma_until(1)?.map(|s| s.ticks))
    }

    pub(super) fn step_dma_until(
        &mut self,
        left: u32,
    ) -> Result<Option<crate::devices::dma::Service>, BusFault> {
        let stable_read = self.control[5] & 0x0f00_0000 != 0;
        let deadline = left.min(self.gpu.ticks_to_event());
        let service = self.io.step_dma(
            self.ram.as_mut_slice(),
            &mut self.gpu,
            stable_read,
            deadline,
        )?;
        self.latch_gpu_irq();
        Ok(service)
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

impl Ps1Bus {
    #[inline]
    fn load(&mut self, addr: u32, width: Width) -> Result<u32, BusFault> {
        let len = bytes(width);
        match self.decode(addr, len)? {
            Target::Ram(offset) => read_le(self.ram(), offset, len),
            Target::Scratch(offset) => read_le(self.scratch.as_slice(), offset, len),
            Target::Bios(offset) => read_le(self.bios.as_deref().unwrap_or(&[]), offset, len),
            // No expansion is attached: the bus reads all ones.
            Target::Dev0 | Target::Dev8 => Ok(width_mask(len)),
            Target::Control(index) => Ok(self.control[index]),
            Target::Dram => Ok(self.dram),
            Target::CacheControl => Ok(self.cache_control),
            // Typical cache-on reads of undriven lanes are zero, with the low
            // address byte appearing at 16-byte boundaries (psx-spx).
            Target::TimerPadding if self.cache_control & CODE_CACHE != 0 => {
                Ok(if addr & 15 == 0 { addr & 255 } else { 0 })
            }
            // Cache-off reads can see the instruction bus. Its value is unmodeled.
            Target::TimerPadding => Err(BusFault::Unsupported),
            Target::Device(p) => self.io.read(p, width),
            Target::Gp0 => self.gpu.read_gp0(),
            Target::Gp1 => Ok(self.gpu.status_at(self.io.timing.beam())),
            Target::Post => Err(BusFault::Unsupported),
        }
    }

    #[inline]
    fn store(&mut self, addr: u32, width: Width, value: u32) -> Result<(), BusFault> {
        let len = bytes(width);
        match self.decode(addr, len)? {
            Target::Device(p) => self.io.write(p, width, value)?,
            Target::Gp0 => {
                self.gpu.write_gp0(value)?;
                self.latch_gpu_irq();
            }
            Target::Gp1 => {
                self.gpu.write_gp1(value)?;
                self.io.timing.set_video(self.gpu.video());
            }
            Target::Control(index) => self.write_control(index, value)?,
            Target::Dram => {
                self.ram_window = ram_window(value).ok_or(BusFault::Unsupported)?;
                self.dram = value;
            }
            // Bits 6 and 10 read zero.
            Target::CacheControl => self.cache_control = value & !0x440,
            // Neither the empty expansion port nor timer padding latches writes.
            Target::Dev8 | Target::TimerPadding => {}
            Target::Post => self.post = value as u8,
            Target::Bios(_) | Target::Dev0 => return Err(BusFault::Unsupported),
            target => {
                let dst = self.memory_mut(target, len)?;
                match width {
                    Width::Byte => dst[0] = value as u8,
                    Width::Half => dst.copy_from_slice(&(value as u16).to_le_bytes()),
                    Width::Word => dst.copy_from_slice(&value.to_le_bytes()),
                }
            }
        }
        Ok(())
    }

    fn store_masked(&mut self, aligned: u32, value: u32, lanes: u8) -> Result<(), BusFault> {
        if lanes & !0x0f != 0 {
            return Err(BusFault::Unsupported);
        }
        if lanes == 0x0f {
            return self.store(aligned, Width::Word, value);
        }
        let target = self.decode(aligned, 4)?;
        if matches!(target, Target::TimerPadding) {
            return Ok(());
        }
        if let Target::Device(p) = target
            && let Some(Register::Dma(reg)) = Register::decode(p, 4)
        {
            let mask = u32::from_le_bytes(core::array::from_fn(|i| {
                if lanes & (1 << i) != 0 { 255 } else { 0 }
            }));
            self.io.write_dma(reg, value, mask);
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

    #[cold]
    fn count_mmio(counts: &mut [u64; 8], addr: u32) {
        let device = match addr & 0x1fff_ffff {
            0x1f80_1810..=0x1f80_1817 => 0,
            0x1f80_1c00..=0x1f80_1fff => 1,
            0x1f80_1800..=0x1f80_1803 => 2,
            0x1f80_1080..=0x1f80_10ff => 3,
            0x1f80_1100..=0x1f80_112f => 4,
            0x1f80_1040..=0x1f80_105f => 5,
            0x1f80_1820..=0x1f80_1827 => 6,
            0x1f80_1000..=0x1f80_1fff => 7,
            _ => return,
        };
        counts[device] += 1;
    }

    fn record<T>(&mut self, result: Result<T, BusFault>, access: Access) -> Result<T, BusFault> {
        if let Some(counts) = &mut self.mmio_counts
            && let Access::Read { addr, .. } | Access::Write { addr, .. } = access
        {
            Self::count_mmio(counts, addr);
        }
        if matches!(result, Err(BusFault::Unsupported)) {
            self.refused = Some(access);
        }
        result
    }
}

impl cpu_r3000a::PlainMemory for Ps1Bus {
    #[inline]
    fn instruction(&self, pc: u32) -> Option<u32> {
        if pc & 3 != 0 {
            return None;
        }
        // Every supported DRAM configuration maps the first RAM_SIZE
        // bytes in KUSEG and KSEG0. Leave the low exception and A0/B0/C0
        // call vectors to the decoder, including when there is no BIOS.
        let direct = pc & 0x7fff_ffff;
        if (0xc4..RAM_SIZE as u32).contains(&direct) {
            let (words, _) = self.ram().as_chunks::<4>();
            return Some(u32::from_le_bytes(words[direct as usize >> 2]));
        }
        let address = pc & 0x1fff_ffff;
        // KUSEG's direct window and the KSEG0/KSEG1 aliases are executable.
        if pc >= 0x2000_0000 && !(0x8000_0000..0xc000_0000).contains(&pc) {
            return None;
        }
        if address < self.ram_window {
            let offset = (address as usize) & (RAM_SIZE - 1);
            // A direct boot has no BIOS handler behind the three call vectors.
            if matches!(offset, 0xa0 | 0xb0 | 0xc0) && self.bios.is_none() {
                return None;
            }
            // An aligned guest PC names one complete little-endian word.
            // Read live RAM so guest stores through another alias take effect.
            let (words, _) = self.ram().as_chunks::<4>();
            return Some(u32::from_le_bytes(words[offset >> 2]));
        }
        if !(BIOS_BASE..BIOS_BASE + 512 * 1024).contains(&address) {
            return None;
        }
        let offset = (address - BIOS_BASE) as usize;
        let rom = self.bios.as_deref()?;
        Some(u32::from_le_bytes(
            rom.get(offset..offset + 4)?.try_into().ok()?,
        ))
    }

    #[inline]
    fn burst_reader(&self, pc: u32) -> impl Fn(&Self, u32) -> Option<u32> + use<> {
        // Every mapped RAM bank consists of complete 2 MiB mirrors. The
        // title may overwrite instructions, but cannot remap DRAM in a burst.
        // A boot without firmware must preserve the three BIOS call traps.
        const MASK: u32 = !(RAM_SIZE as u32 - 1);
        let tag = if self.bios.is_some() && self.ram_offset(pc).is_some() {
            pc & MASK
        } else {
            u32::MAX
        };
        move |bus, addr| {
            if addr & (MASK | 3) == tag {
                let offset = addr as usize & (RAM_SIZE - 1);
                let (words, _) = bus.ram().as_chunks::<4>();
                Some(u32::from_le_bytes(words[offset >> 2]))
            } else {
                cpu_r3000a::PlainMemory::instruction(bus, addr)
            }
        }
    }

    #[inline]
    fn ram_word_mut(&mut self, address: u32) -> Option<&mut [u8; 4]> {
        self.timed_word(address).map(|(bytes, _)| bytes)
    }

    #[inline]
    fn timed_word(&mut self, address: u32) -> Option<(&mut [u8; 4], u32)> {
        // PlainMemory supplies the aligned word even for a subword
        // transfer. Masking into a complete mirror guarantees a whole word.
        debug_assert_eq!(address & 3, 0);
        if let Some(offset) = self.ram_offset(address) {
            let (words, _) = self.ram_mut().as_chunks_mut::<4>();
            return Some((&mut words[offset >> 2], RAM_LOAD_WAIT));
        }
        let offset = (address & !0x8000_0000).wrapping_sub(SCRATCH_BASE) as usize;
        if offset < SCRATCH_SIZE && self.cache_control & SCRATCH_ENABLE == SCRATCH_ENABLE {
            return Some((self.scratch.get_mut(offset..)?.first_chunk_mut()?, 0));
        }
        None
    }

    #[inline(never)]
    fn stable_load(&self, address: u32, width: Width) -> Option<u32> {
        if !matches!(address >> 29, 0 | 4 | 5) {
            return None;
        }
        let physical = address & 0x1fff_ffff;
        // The geometry clock fixes readiness until the GPU deadline. A
        // command write, DMA or display edge ends the burst first. Exact
        // texture timing can require an observation and stays scalar.
        #[cfg(feature = "geometry-timing")]
        if physical == GP1 && width == Width::Word {
            return Some(self.gpu.status_for_beam(self.io.timing.stable_beam()?));
        }
        self.io.stable_load(physical, width)
    }

    #[inline(never)]
    fn timed_load(&self, address: u32, width: Width, elapsed: u32) -> Option<u32> {
        let offset = (address & 0x1fff_ffff).wrapping_sub(0x1f80_1100);
        if offset <= 0x20
            && offset & 15 == 0
            && width != Width::Byte
            && matches!(address >> 29, 0 | 4 | 5)
        {
            return self
                .io
                .timing
                .count_at((offset >> 4) as usize, elapsed)
                .map(u32::from);
        }
        self.stable_load(address, width)
    }

    #[inline]
    fn ram_word_id(&self, address: u32) -> Option<usize> {
        self.ram_offset(address)
    }

    #[inline]
    fn is_ram(&self, address: u32) -> bool {
        self.ram_offset(address).is_some()
    }
}

impl Bus for Ps1Bus {
    #[inline]
    fn load_wait(&self, addr: u32) -> u32 {
        if self.ram_offset(addr).is_some() {
            RAM_LOAD_WAIT
        } else {
            0
        }
    }

    fn fetch32(&mut self, addr: u32) -> Result<u32, BusFault> {
        if let Some(word) = cpu_r3000a::PlainMemory::instruction(self, addr) {
            return Ok(word);
        }
        // Live RAM and ROM were checked above. Use the bus decoder to report
        // the exact fault on the cold path, including the non-executable scratchpad.
        let result = self.decode(addr, 4).and_then(|target| match target {
            Target::Scratch(_) => Err(BusFault::Unmapped),
            _ => Err(BusFault::Unsupported),
        });
        self.record(result, Access::Fetch(addr))
    }

    fn read(&mut self, addr: u32, width: Width) -> Result<u32, BusFault> {
        let result = self.load(addr, width);
        let bytes = bytes(width) as u8;
        self.record(result, Access::Read { addr, bytes })
    }

    /// A discarded load still performs device side effects, including GPUREAD.
    fn read_discarded(&mut self, addr: u32, width: Width) -> Result<(), BusFault> {
        let len = bytes(width);
        let result = match self.decode(addr, len) {
            Ok(Target::Gp0) => self.gpu.read_gp0_discarded(),
            Ok(Target::TimerPadding) => Ok(()),
            _ => self.load(addr, width).map(drop),
        };
        let bytes = len as u8;
        self.record(result, Access::Read { addr, bytes })
    }

    fn write(&mut self, addr: u32, width: Width, value: u32) -> Result<(), BusFault> {
        let result = self.store(addr, width, value);
        let bytes = bytes(width) as u8;
        self.record(result, Access::Write { addr, bytes, value })
    }

    fn write_byte(&mut self, addr: u32, source: u32) -> Result<(), BusFault> {
        let result = self.store(addr, Width::Byte, source);
        self.record(
            result,
            Access::Write {
                addr,
                bytes: 1,
                value: source & 0xff,
            },
        )
    }

    fn write_masked32(&mut self, aligned: u32, value: u32, lanes: u8) -> Result<(), BusFault> {
        let result = self.store_masked(aligned, value, lanes);
        let bytes = lanes.count_ones() as u8;
        self.record(
            result,
            Access::Write {
                addr: aligned,
                bytes,
                value,
            },
        )
    }

    /// The code cache takes isolated stores while it is enabled; it is not
    /// modeled, so they change nothing. Otherwise their target is unknown.
    fn isolated_store(&mut self, addr: u32) -> Result<(), BusFault> {
        let result = if self.cache_control & CODE_CACHE != 0 {
            Ok(())
        } else {
            Err(BusFault::Unsupported)
        };
        self.record(
            result,
            Access::Write {
                addr,
                bytes: 4,
                value: 0,
            },
        )
    }
}

emu_common::state_enum!(Access, 0 => Fetch(addr), 1 => Read {addr,bytes}, 2 => Write {addr,bytes,value});

impl Default for Access {
    fn default() -> Self {
        Self::Fetch(0)
    }
}

emu_common::state_fields!(
    Ps1Bus,
    ram, scratch, control, dram, ram_window, cache_control, post, refused, io, gpu;
    |s| ram_window(s.dram) == Some(s.ram_window)
);
