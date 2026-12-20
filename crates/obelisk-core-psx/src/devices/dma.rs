use super::cdrom::Cdrom;
use super::mdec::Mdec;
use audio_spu::Spu;
use cpu_r3000a::BusFault;

/// Graphics endpoint of the PS1-compatible DMA controller.
pub(crate) trait GpuPort {
    #[cfg(feature = "gpu-timing")]
    fn wants_draw_preview(&self) -> bool {
        false
    }
    #[cfg(feature = "gpu-timing")]
    fn preview_words(&mut self, _words: impl Iterator<Item = u32>) {}
    fn dma_ready(&self, from_ram: bool) -> bool;
    fn dma_polygon(&mut self, _words: &[[u8; 4]]) -> Result<bool, BusFault> {
        Ok(false)
    }
    fn dma_write_prefix(&self) -> u32 {
        0
    }
    fn dma_word_ready(&self, from_ram: bool) -> bool;
    fn write_gp0(&mut self, word: u32) -> Result<(), BusFault>;
    fn read_gp0(&mut self) -> Result<u32, BusFault>;
}

const ADDRESS_MASK: u32 = 0x00ff_ffff;
const BUSY: u32 = 1 << 24;
const FORCE_START: u32 = 1 << 28;
const BUS_ERROR: u32 = 1 << 15;
const MASTER_ENABLE: u32 = 1 << 23;
const FLAGS: u32 = 0x7f00_0000;
const MASTER_FLAG: u32 = 1 << 31;
const LIST_HEADER_TICKS: u32 = 9;
// The SCPH-5501 DGL sweep measures about ten clocks per empty node while
// the CPU continues polling DMA2. Model three of those clocks as bus grants
// before the next header. The exact arbitration split is an estimate.
const EMPTY_NODE_PERIOD: u32 = 10;
const EMPTY_NODE_CPU_TICKS: u32 = 3;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Port {
    MdecIn,
    MdecOut,
    Gpu,
    Cd,
    Spu,
    Otc,
}

impl Port {
    fn number(self) -> u32 {
        match self {
            Self::MdecIn => 0,
            Self::MdecOut => 1,
            Self::Gpu => 2,
            Self::Cd => 3,
            Self::Spu => 4,
            Self::Otc => 6,
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Register {
    Address(Port),
    Block(Port),
    Control(Port),
    Priority,
    Interrupt,
}

impl Register {
    pub(crate) fn decode(addr: u32) -> Option<Self> {
        let port = match addr & !15 {
            0x1f80_1080 => Port::MdecIn,
            0x1f80_1090 => Port::MdecOut,
            0x1f80_10a0 => Port::Gpu,
            0x1f80_10b0 => Port::Cd,
            0x1f80_10c0 => Port::Spu,
            0x1f80_10e0 => Port::Otc,
            _ => {
                return match addr {
                    0x1f80_10f0 => Some(Self::Priority),
                    0x1f80_10f4 => Some(Self::Interrupt),
                    _ => None,
                };
            }
        };
        match addr & 15 {
            0 => Some(Self::Address(port)),
            4 => Some(Self::Block(port)),
            8 | 12 => Some(Self::Control(port)),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Burst,
    Slice,
    List,
}

#[derive(Default)]
struct Channel {
    madr: u32,
    bcr: u32,
    chcr: u32,
    addr: u32,
    remaining: u32,
    next_node: u32,
    window_words: u32,
    resume_at: u64,
}

/// MADR is a 24-bit byte address on both the PS1 and the PS2 IOP.
pub(crate) fn advance_address(addr: u32, control: u32, bytes: i32) -> u32 {
    addr.wrapping_add_signed(if control & 2 != 0 { -bytes } else { bytes }) & ADDRESS_MASK
}

impl Channel {
    fn reads_ram(&self) -> bool {
        self.chcr & 1 != 0
    }

    fn mdec_address(&self, offset: i32) -> u32 {
        advance_address(self.addr, self.chcr, offset)
    }

    fn next_address(&self) -> u32 {
        advance_address(self.addr, self.chcr, 4)
    }

    /// Write RAM without changing a peripheral request.
    /// Leave the last word before refill, completion or an event to the
    /// single-word path. An invalid address faults on its own tick.
    fn write_prefix(&mut self, ram: &mut [u8], port: Port, mdec: &mut Mdec, limit: u32) -> u32 {
        let count = (limit - 1).min(self.remaining - 1);
        let moved = match port {
            Port::Otc => {
                let mut moved = 0;
                while moved < count {
                    let Some(word) = ram_word(ram, self.addr) else {
                        break;
                    };
                    self.addr = self.next_address();
                    *word = self.addr.to_le_bytes();
                    moved += 1;
                }
                moved
            }
            Port::MdecOut => mdec.drain_dma(count, |offset, value| {
                let Some(word) = ram_word(ram, self.mdec_address(offset)) else {
                    return false;
                };
                *word = value.to_le_bytes();
                self.addr = self.next_address();
                true
            }),
            _ => unreachable!(),
        };
        self.remaining -= moved;
        moved
    }

    fn mode(&self) -> Result<Mode, BusFault> {
        if self.chcr & (1 << 29) != 0 || (self.chcr & (1 << 8) != 0 && self.chcr & 0x600 != 0) {
            return Err(BusFault::Unsupported);
        }
        match (self.chcr >> 9) & 3 {
            0 => Ok(Mode::Burst),
            1 => Ok(Mode::Slice),
            2 if self.chcr & 3 == 1 => Ok(Mode::List),
            _ => Err(BusFault::Unsupported),
        }
    }
}

/// Most service turns move one word. A list header can take several
/// ticks, and a run of RAM writes performs one step per tick.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Service {
    pub(crate) ticks: u32,
    pub(crate) steps: u32,
}

impl Service {
    fn single(ticks: u32) -> Self {
        Self { ticks, steps: 1 }
    }
}

pub(crate) struct Window<F> {
    pub(crate) stable_spu_read: bool,
    pub(crate) deadline: F,
}

pub(crate) struct Dma {
    channels: [Channel; 6],
    dpcr: u32,
    dicr: u32,
    armed: bool,
    candidates: [Port; 6],
    candidate_count: usize,
    cpu_turn: bool,
    clock: u64,
    irq_edge: bool,
}

impl Dma {
    pub(crate) fn new() -> Self {
        Self {
            channels: [
                Channel::default(),
                Channel::default(),
                Channel::default(),
                Channel::default(),
                Channel::default(),
                Channel {
                    chcr: 2,
                    ..Default::default()
                },
            ],
            dpcr: 0x0765_4321,
            dicr: 0,
            armed: false,
            candidates: [Port::Gpu; 6],
            candidate_count: 0,
            cpu_turn: false,
            clock: 0,
            irq_edge: false,
        }
    }

    pub(crate) fn read(&self, reg: Register) -> u32 {
        match reg {
            Register::Address(p) => self.channels[p as usize].madr,
            Register::Block(p) => self.channels[p as usize].bcr,
            Register::Control(p) => self.channels[p as usize].chcr,
            Register::Priority => self.dpcr,
            Register::Interrupt => self.dicr,
        }
    }

    pub(crate) fn write(&mut self, reg: Register, value: u32, mask: u32) {
        let merged = (self.read(reg) & !mask) | (value & mask);
        match reg {
            Register::Address(p) => self.channels[p as usize].madr = merged & ADDRESS_MASK,
            Register::Block(p) => self.channels[p as usize].bcr = merged,
            Register::Control(p) => {
                let ch = &mut self.channels[p as usize];
                ch.chcr = match p {
                    Port::MdecIn | Port::MdecOut | Port::Gpu | Port::Cd | Port::Spu => {
                        merged & 0x7177_0703
                    }
                    Port::Otc => (merged & 0x5100_0000) | 2,
                };
                if ch.chcr & BUSY == 0 {
                    ch.remaining = 0;
                    ch.window_words = 0;
                    ch.resume_at = 0;
                }
                self.update_armed();
            }
            Register::Priority => {
                self.dpcr = merged;
                self.update_armed();
            }
            Register::Interrupt => {
                let flags = self.dicr & FLAGS & !(value & mask);
                self.set_dicr((merged & 0x00ff_803f) | flags);
            }
        }
    }

    fn set_dicr(&mut self, bits: u32) {
        let level = bits & BUS_ERROR != 0 || (bits & MASTER_ENABLE != 0 && bits & FLAGS != 0);
        self.irq_edge |= level && self.dicr & MASTER_FLAG == 0;
        self.dicr = (bits & !MASTER_FLAG) | if level { MASTER_FLAG } else { 0 };
    }

    pub(crate) fn take_irq_edge(&mut self) -> bool {
        core::mem::take(&mut self.irq_edge)
    }

    fn enabled(&self, port: Port) -> bool {
        self.dpcr & (8 << (4 * port.number())) != 0 && self.channels[port as usize].chcr & BUSY != 0
    }

    // Only the channel that won arbitration may consume more than one
    // bus tick. Avoid polling every peripheral on CPU grants, blocked
    // requests, list nodes and ordinary single-word DMA.
    fn write_limit(&self, port: Port, deadline: impl FnOnce() -> u32) -> u32 {
        let channel = &self.channels[port as usize];
        if (port == Port::Otc || (port != Port::MdecIn && channel.remaining >= 3))
            && channel.chcr & (1 << 8) == 0
        {
            let left = deadline();
            if left > 2 {
                return left.min(self.ticks_to_resume());
            }
        }
        0
    }

    fn update_armed(&mut self) {
        // CHCR and DPCR determine the candidate order. Device requests and
        // chopping deadlines still have to be sampled at each arbitration.
        let mut count = 0;
        for port in [
            Port::MdecIn,
            Port::MdecOut,
            Port::Gpu,
            Port::Cd,
            Port::Spu,
            Port::Otc,
        ] {
            if self.enabled(port) {
                self.candidates[count] = port;
                count += 1;
            }
        }
        self.candidates[..count].sort_unstable_by_key(|port| {
            let channel = port.number();
            (
                (self.dpcr >> (4 * channel)) & 7,
                core::cmp::Reverse(channel),
            )
        });
        self.candidate_count = count;
        self.armed = count != 0;
        if !self.armed {
            self.cpu_turn = false;
        }
    }

    pub(crate) fn advance(&mut self, ticks: u32) {
        self.clock += u64::from(ticks);
    }

    pub(crate) fn armed(&self) -> bool {
        self.armed
    }

    #[cfg(test)]
    pub(crate) fn cpu_turn(&self) -> bool {
        self.cpu_turn
    }

    pub(crate) fn take_cpu_turn(&mut self) -> bool {
        core::mem::take(&mut self.cpu_turn)
    }

    /// The mandatory CPU grant may use the rest of an empty node's
    /// window only if no other channel could take its second tick.
    pub(crate) fn sole_channel_waiting(&self) -> bool {
        self.candidate_count == 1
            && self.clock < self.channels[self.candidates[0] as usize].resume_at
    }

    pub(crate) fn audio_armed(&self) -> bool {
        self.enabled(Port::Cd) || self.enabled(Port::Spu)
    }

    /// Called after this tick's arbitration found no channel requesting the bus.
    pub(crate) fn ticks_to_resume(&self) -> u32 {
        if !self.armed {
            return u32::MAX;
        }
        self.channels
            .iter()
            .filter_map(|ch| ch.resume_at.checked_sub(self.clock).filter(|&n| n != 0))
            .min()
            .and_then(|n| u32::try_from(n).ok())
            .unwrap_or(u32::MAX)
    }

    #[inline(always)]
    fn eligible(&self, port: Port, gpu: &impl GpuPort, spu: &Spu, cd: &Cdrom, mdec: &Mdec) -> bool {
        let ch = &self.channels[port as usize];
        if self.clock < ch.resume_at {
            return false;
        }
        let first = ch.remaining == 0;
        let forced = ch.chcr & FORCE_START != 0;
        match port {
            Port::MdecIn => mdec.dma_in(),
            Port::MdecOut => mdec.dma_out(),
            Port::Cd => cd.dma_ready(first) && (!first || forced || ch.chcr & (1 << 9) != 0),
            Port::Spu => spu.dma_ready(ch.reads_ram(), first && !forced),
            Port::Otc => !first || forced,
            Port::Gpu if first => forced || gpu.dma_ready(ch.reads_ram()),
            Port::Gpu => gpu.dma_word_ready(ch.reads_ram()),
        }
    }

    fn select(&self, gpu: &impl GpuPort, spu: &Spu, cd: &Cdrom, mdec: &Mdec) -> Option<Port> {
        self.candidates[..self.candidate_count]
            .iter()
            .copied()
            .find(|&p| self.eligible(p, gpu, spu, cd, mdec))
    }

    fn stop(&mut self, port: Port) {
        let ch = &mut self.channels[port as usize];
        ch.chcr &= !(BUSY | FORCE_START);
        ch.resume_at = 0;
        ch.window_words = 0;
        ch.remaining = 0;
        self.update_armed();
    }

    fn bus_error(&mut self, port: Port) {
        self.stop(port);
        self.set_dicr(self.dicr | BUS_ERROR);
    }

    fn end_unit(&mut self, port: Port, mode: Mode) {
        let ch = &mut self.channels[port as usize];
        let done = match mode {
            Mode::Burst => true,
            Mode::Slice => {
                ch.madr = ch.addr;
                ch.bcr = ch.bcr.wrapping_sub(1 << 16);
                ch.bcr >> 16 == 0
            }
            Mode::List => {
                ch.madr = ch.next_node;
                ch.madr == ADDRESS_MASK
            }
        };
        if done {
            self.stop(port);
        } else {
            self.cpu_turn = true;
        }
        let bit = 1 << port.number();
        if self.dicr & (bit << 16) != 0 && (done || self.dicr & bit != 0) {
            self.set_dicr(self.dicr | (bit << 24));
        }
    }

    #[cfg(test)]
    pub(crate) fn step(
        &mut self,
        ram: &mut [u8],
        gpu: &mut impl GpuPort,
        spu: &mut Spu,
        cd: &mut Cdrom,
        mdec: &mut Mdec,
        stable_spu_read: bool,
    ) -> Result<Option<u32>, BusFault> {
        let window = Window {
            stable_spu_read,
            deadline: |_: &Spu, _: &Cdrom| 1,
        };
        self.step_until(ram, gpu, spu, cd, mdec, window)
            .map(|s| s.map(|v| v.ticks))
    }

    pub(crate) fn step_until(
        &mut self,
        ram: &mut [u8],
        gpu: &mut impl GpuPort,
        spu: &mut Spu,
        cd: &mut Cdrom,
        mdec: &mut Mdec,
        window: Window<impl FnOnce(&Spu, &Cdrom) -> u32>,
    ) -> Result<Option<Service>, BusFault> {
        if self.take_cpu_turn() {
            return Ok(None);
        }
        let Some(port) = self.select(gpu, spu, cd, mdec) else {
            return Ok(None);
        };
        let limit = self.write_limit(port, || (window.deadline)(spu, cd));
        let ch = &mut self.channels[port as usize];
        let mode = ch.mode()?;
        if matches!(port, Port::MdecIn | Port::MdecOut)
            && (mode == Mode::List || ch.reads_ram() != (port == Port::MdecIn))
        {
            return Err(BusFault::Unsupported);
        }
        if port == Port::Cd && (ch.reads_ram() || mode == Mode::List) {
            return Err(BusFault::Unsupported);
        }
        if port == Port::Spu && (mode == Mode::List || (!ch.reads_ram() && !window.stable_spu_read))
        {
            return Err(BusFault::Unsupported);
        }
        if ch.remaining == 0 {
            ch.addr = ch.madr & !3;
            ch.chcr &= !FORCE_START;
            if mode == Mode::List {
                let Some(word) = ram_word(ram, ch.addr) else {
                    self.bus_error(port);
                    return Ok(Some(Service::single(1)));
                };
                let header = u32::from_le_bytes(*word);
                ch.next_node = header & ADDRESS_MASK;
                ch.remaining = header >> 24;
                ch.addr = (ch.addr + 4) & ADDRESS_MASK;
                if ch.remaining != 0 {
                    return Ok(Some(Service::single(LIST_HEADER_TICKS)));
                }
                let ticks = if ch.next_node == ADDRESS_MASK {
                    LIST_HEADER_TICKS
                } else {
                    ch.resume_at = self.clock + u64::from(EMPTY_NODE_PERIOD);
                    EMPTY_NODE_PERIOD - EMPTY_NODE_CPU_TICKS
                };
                self.end_unit(port, mode);
                return Ok(Some(Service::single(ticks)));
            }
            ch.remaining = u32::from((ch.bcr as u16).wrapping_sub(1)) + 1;
        }

        #[cfg(feature = "gpu-timing")]
        if port == Port::Gpu && ch.reads_ram() && ch.chcr & 2 == 0 && gpu.wants_draw_preview() {
            preview_words(ram, ch, mode, gpu);
        }

        if limit > 2 {
            // A contiguous list polygon may finish before every deadline.
            // Keep completions that can signal IRQ3 on their own bus tick.
            let n = ch.remaining;
            if port == Port::Gpu
                && mode == Mode::List
                && (4..=12).contains(&n)
                && n < limit
                && (self.dicr & (1 << (16 + port.number())) == 0
                    || (ch.next_node != ADDRESS_MASK && self.dicr & (1 << port.number()) == 0))
                && let Some(offset) = ram_offset(ch.addr)
                && offset + n as usize * 4 <= 0x0020_0000
                && let Some(bytes) = ram.get(offset..offset + n as usize * 4)
                && gpu.dma_polygon(bytes.as_chunks::<4>().0)?
            {
                ch.addr = (ch.addr + n * 4) & ADDRESS_MASK;
                ch.remaining = 0;
                self.end_unit(port, mode);
                return Ok(Some(Service { ticks: n, steps: n }));
            }

            // A prefix never consumes a completion, FIFO transition, or the
            // last tick before another channel can become eligible.
            let count = (limit - 1).min(ch.remaining - 1);
            let moved = match port {
                Port::Otc | Port::MdecOut => ch.write_prefix(ram, port, mdec, limit),
                Port::Cd => {
                    let n = cd.drain_words(count, |value| {
                        let Some(word) = ram_word(ram, ch.addr) else {
                            return false;
                        };
                        *word = value;
                        ch.addr = ch.next_address();
                        true
                    });
                    ch.remaining -= n;
                    n
                }
                Port::Spu | Port::Gpu => {
                    let ready = if port == Port::Spu {
                        spu.dma_window(ch.reads_ram()).saturating_sub(1)
                    } else if ch.reads_ram() {
                        gpu.dma_write_prefix()
                    } else {
                        0
                    };
                    let mut n = 0;
                    while n < count.min(ready) {
                        let Some(word) = ram_word(ram, ch.addr) else {
                            break;
                        };
                        if port == Port::Gpu {
                            if !gpu.dma_word_ready(true) {
                                break;
                            }
                            gpu.write_gp0(u32::from_le_bytes(*word))?;
                        } else if ch.reads_ram() {
                            spu.dma_write(u32::from_le_bytes(*word))
                                .map_err(|_| BusFault::Unsupported)?;
                        } else {
                            *word = spu
                                .dma_read()
                                .map_err(|_| BusFault::Unsupported)?
                                .to_le_bytes();
                        }
                        ch.addr = ch.next_address();
                        ch.remaining -= 1;
                        n += 1;
                    }
                    n
                }
                Port::MdecIn => 0,
            };
            if moved != 0 {
                return Ok(Some(Service {
                    ticks: moved,
                    steps: moved,
                }));
            }
        }

        let addr = if port == Port::MdecOut {
            ch.mdec_address(mdec.dma_offset())
        } else {
            ch.addr
        };
        let Some(word) = ram_word(ram, addr) else {
            self.bus_error(port);
            return Ok(Some(Service::single(1)));
        };
        let next = ch.next_address();
        match port {
            Port::MdecIn => mdec.write(u32::from_le_bytes(*word))?,
            Port::MdecOut => *word = mdec.read()?.to_le_bytes(),
            Port::Cd => {
                for byte in word {
                    *byte = cd.read(2).map_err(|_| BusFault::Unsupported)?;
                }
            }
            Port::Otc => {
                *word = (if ch.remaining == 1 {
                    ADDRESS_MASK
                } else {
                    next
                })
                .to_le_bytes()
            }
            Port::Spu if ch.reads_ram() => spu
                .dma_write(u32::from_le_bytes(*word))
                .map_err(|_| BusFault::Unsupported)?,
            Port::Spu => {
                *word = spu
                    .dma_read()
                    .map_err(|_| BusFault::Unsupported)?
                    .to_le_bytes()
            }
            Port::Gpu if ch.reads_ram() => gpu.write_gp0(u32::from_le_bytes(*word))?,
            Port::Gpu => *word = gpu.read_gp0()?.to_le_bytes(),
        }
        ch.addr = next;
        ch.remaining -= 1;
        if ch.chcr & (1 << 8) != 0 {
            ch.madr = next;
            ch.bcr = (ch.bcr & 0xffff_0000) | ch.remaining;
            ch.window_words += 1;
            if ch.window_words == 1 << ((ch.chcr >> 16) & 7) {
                ch.window_words = 0;
                // The current transfer consumes one tick before the CPU window opens.
                ch.resume_at = self.clock + 1 + (1 << ((ch.chcr >> 20) & 7));
            }
        }
        if ch.remaining == 0 {
            self.end_unit(port, mode);
        }
        Ok(Some(Service::single(1)))
    }
}

/// Read a bounded hint from ordinary RAM. DMA still fetches every real word
/// on its original tick, including headers and links changed by other writers.
#[cfg(feature = "gpu-timing")]
fn preview_words(ram: &[u8], channel: &Channel, mode: Mode, gpu: &mut impl GpuPort) {
    let read = |addr: u32| {
        let i = ram_offset(addr)?;
        Some(u32::from_le_bytes(ram.get(i..i + 4)?.try_into().ok()?))
    };
    let (mut addr, mut count, mut link) = (channel.addr, channel.remaining, channel.next_node);
    // Empty or cyclic lists also need a bound. Read only as far as the
    // decoder consumes, so a feedback hazard never scans the rest of an OT.
    let mut headers = 0;
    let words = std::iter::from_fn(|| {
        while count == 0 {
            if mode != Mode::List || link == ADDRESS_MASK || link & 3 != 0 || headers == 4096 {
                return None;
            }
            let header = read(link)?;
            headers += 1;
            addr = (link + 4) & ADDRESS_MASK;
            count = header >> 24;
            link = header & ADDRESS_MASK;
        }
        let word = read(addr)?;
        count -= 1;
        addr = (addr + 4) & ADDRESS_MASK;
        Some(word)
    });
    gpu.preview_words(words.take(32768));
}

fn ram_offset(addr: u32) -> Option<usize> {
    (addr < 0x0080_0000).then_some(addr as usize & 0x001f_fffc)
}

fn ram_word(ram: &mut [u8], addr: u32) -> Option<&mut [u8; 4]> {
    let offset = ram_offset(addr)?;
    ram.get_mut(offset..offset + 4)?.try_into().ok()
}

emu_common::state_fields!(
    Channel,
    madr,
    bcr,
    chcr,
    addr,
    remaining,
    next_node,
    window_words,
    resume_at
);

impl emu_common::state::State for Dma {
    fn state(&mut self, stream: &mut emu_common::state::Stream<'_>) -> emu_common::state::Result {
        self.channels.state(stream)?;
        self.dpcr.state(stream)?;
        self.dicr.state(stream)?;
        self.armed.state(stream)?;
        self.cpu_turn.state(stream)?;
        self.clock.state(stream)?;
        self.irq_edge.state(stream)?;
        if stream.reading() {
            let armed = self.armed;
            self.update_armed();
            if self.armed != armed {
                return Err(emu_common::state::InvalidState);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod arbitration_tests {
    use super::*;
    use emu_common::state::{State, Stream};

    #[test]
    fn single_word_transfers_do_not_query_the_group_deadline() {
        let mut dma = Dma::new();
        for port in [Port::Gpu, Port::Cd, Port::Spu, Port::MdecIn, Port::MdecOut] {
            assert_eq!(dma.write_limit(port, || panic!("unexpected deadline")), 0);
        }
        let index = Port::MdecOut as usize;
        dma.channels[index].remaining = 2;
        assert_eq!(dma.write_limit(Port::MdecOut, || panic!()), 0);
        dma.channels[index].remaining = 3;
        assert_eq!(dma.write_limit(Port::MdecOut, || 8), 8);
        assert_eq!(dma.write_limit(Port::MdecOut, || 2), 0);
        dma.channels[index].chcr |= 1 << 8;
        assert_eq!(dma.write_limit(Port::MdecOut, || panic!()), 0);
    }

    #[test]
    fn channel_order_follows_priority_enable_and_state_restore() {
        let mut dma = Dma::new();
        for port in [Port::Gpu, Port::Spu, Port::Otc] {
            dma.write(Register::Control(port), BUSY, u32::MAX);
        }
        let priorities = (8 << 24) | (12 << 16) | (8 << 8);
        dma.write(Register::Priority, priorities, u32::MAX);
        fn order(dma: &Dma) -> Vec<u32> {
            dma.candidates[..dma.candidate_count]
                .iter()
                .map(|p| p.number())
                .collect()
        }
        assert_eq!(order(&dma), [6, 2, 4]); // equal priority goes to the higher channel
        let mut saved = [0; 512];
        dma.state(&mut Stream::Write(&mut saved)).unwrap();
        dma.write(Register::Priority, 0, u32::MAX);
        assert!(!dma.armed());
        dma.state(&mut Stream::Read(&saved)).unwrap();
        assert_eq!(order(&dma), [6, 2, 4]);
        dma.write(Register::Priority, 15 << 24, 15 << 24);
        assert_eq!(order(&dma), [2, 4, 6]);
        dma.write(Register::Control(Port::Gpu), 0, BUSY);
        assert_eq!(order(&dma), [4, 6]);
    }
}
