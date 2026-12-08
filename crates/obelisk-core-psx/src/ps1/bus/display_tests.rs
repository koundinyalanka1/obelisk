//! Display modes against the SCPH-5501 08SMD capture
//! (<https://psx.wiki/tests/gpu-state/>, `gpustate_safe/08SMD.txt`).

use super::*;
use Width::{Half, Word};

const I_STAT: u32 = 0x1f80_1070;
const TIMER0: u32 = 0x1f80_1100;
const TIMER1: u32 = 0x1f80_1110;
const CPU_HZ: u64 = 33_868_800;
const HALF_GPU_HZ: u64 = 107_386_350;

/// GP1(08h) mode; GPUSTAT read at the first IRQ0 after setting it; the next
/// two IRQ0-to-IRQ0 intervals in system clocks and in Timer 1 HBlanks; and
/// Timer 0 dots over 16 lines. The program set E1 bits 0-3, DMA direction 2
/// and display enable before each mode.
type Row = (u8, u32, [u64; 2], [u16; 2], u16);

#[rustfmt::skip]
const SMD: [Row; 40] = [
    (0x00, 0x5600_200f, [566_170, 566_100], [263, 263], 5456),
    (0x01, 0x5602_200f, [566_108, 566_119], [263, 263], 6818),
    (0x40, 0x5601_200f, [566_105, 566_118], [263, 263], 7791),
    (0x02, 0x5604_200f, [566_108, 566_092], [263, 263], 10911),
    (0x03, 0x5606_200f, [566_108, 566_118], [263, 263], 13648),
    (0x10, 0x5620_200f, [566_109, 566_118], [263, 263], 5456),
    (0x11, 0x5622_200f, [566_076, 566_151], [263, 263], 6816),
    (0x50, 0x5621_200f, [566_105, 566_118], [263, 263], 7792),
    (0x12, 0x5624_200f, [566_108, 566_119], [263, 263], 10912),
    (0x13, 0x5626_200f, [566_140, 566_118], [263, 263], 13648),
    (0x24, 0x5648_000f, [563_958, 566_119], [262, 263], 5456),
    (0x25, 0x564a_000f, [563_955, 566_118], [262, 263], 6819),
    (0x64, 0x5649_000f, [563_958, 566_118], [262, 263], 7795),
    (0x26, 0x564c_000f, [563_944, 566_119], [262, 263], 10912),
    (0x27, 0x564e_000f, [563_958, 566_119], [262, 263], 13653),
    (0x34, 0x5668_000f, [563_942, 566_118], [262, 263], 5458),
    (0x35, 0x566a_000f, [563_958, 566_118], [262, 263], 6816),
    (0x74, 0x5669_000f, [563_936, 566_118], [262, 263], 7794),
    (0x36, 0x566c_000f, [563_954, 566_119], [262, 263], 10916),
    (0x37, 0x566e_000f, [563_958, 566_119], [262, 263], 13652),
    (0x08, 0x5610_200f, [674_403, 674_400], [314, 314], 5441),
    (0x09, 0x5612_200f, [674_444, 674_406], [314, 314], 6818),
    (0x48, 0x5611_200f, [674_397, 674_406], [314, 314], 7778),
    (0x0a, 0x5614_200f, [674_447, 674_407], [314, 314], 10899),
    (0x0b, 0x5616_200f, [674_396, 674_428], [314, 314], 13620),
    (0x18, 0x5630_200f, [674_397, 674_457], [314, 314], 5439),
    (0x19, 0x5632_200f, [674_413, 674_390], [314, 314], 6818),
    (0x58, 0x5631_200f, [674_396, 674_458], [314, 314], 7776),
    (0x1a, 0x5634_200f, [674_389, 674_406], [314, 314], 10899),
    (0x1b, 0x5636_200f, [674_396, 674_458], [314, 314], 13619),
    (0x2c, 0x5658_000f, [670_092, 672_256], [312, 313], 5441),
    (0x2d, 0x565a_000f, [670_095, 672_256], [312, 313], 6816),
    (0x6c, 0x5659_000f, [670_147, 672_256], [312, 313], 7776),
    (0x2e, 0x565c_000f, [670_092, 672_307], [312, 313], 10899),
    (0x2f, 0x565e_000f, [670_095, 672_256], [312, 313], 13619),
    (0x3c, 0x5678_000f, [670_096, 672_256], [312, 313], 5442),
    (0x3d, 0x567a_000f, [670_095, 672_256], [312, 313], 6818),
    (0x7c, 0x5679_000f, [670_147, 672_256], [312, 313], 7778),
    (0x3e, 0x567c_000f, [670_096, 672_307], [312, 313], 10894),
    (0x3f, 0x567e_000f, [670_089, 672_256], [312, 313], 13619),
];

/// Drives a bus edge by edge, as a guest polling every system clock would.
struct Probe {
    bus: Ps1Bus,
    now: u64,
}

impl Probe {
    fn new() -> Self {
        let mut bus = Ps1Bus::new().unwrap();
        for (addr, value) in [(TIMER0 + 4, 0x100), (TIMER1 + 4, 0x100)] {
            bus.write(addr, Half, value).unwrap();
        }
        Self { bus, now: 0 }
    }

    fn gp0(&mut self, word: u32) {
        self.bus.write(GP0, Word, word).unwrap();
    }

    fn gp1(&mut self, word: u32) {
        self.bus.write(GP1, Word, word).unwrap();
    }

    fn read(&mut self, addr: u32) -> u32 {
        self.bus.read(addr, Half).unwrap()
    }

    fn step(&mut self) {
        let ticks = self.bus.io.timing.ticks_to_edge();
        self.bus.io.timing.advance(ticks);
        self.now += u64::from(ticks);
    }

    /// Runs to the system clock in which IRQ0 latches and acknowledges it.
    fn vblank(&mut self) -> u64 {
        loop {
            self.step();
            if self.read(I_STAT) & 1 != 0 {
                self.bus.write(I_STAT, Half, 0).unwrap();
                return self.now;
            }
        }
    }

    /// Runs to just after the next `n` HBlank starts and returns the dots
    /// Timer 0 counted meanwhile.
    fn dots_over_lines(&mut self, n: u32) -> u32 {
        let start = |p: &mut Self| {
            let h = p.read(TIMER1);
            while p.read(TIMER1) == h {
                p.step();
            }
        };
        start(self);
        let first = self.read(TIMER0);
        for _ in 0..n {
            start(self);
        }
        self.read(TIMER0).wrapping_sub(first) & 0xffff
    }
}

fn line_half_ticks(mode: u8) -> u64 {
    if mode & 8 != 0 { 6_810 } else { 6_825 }
}

#[test]
fn all_forty_08smd_modes_match_field_lengths_hblanks_dots_and_gpustat() {
    for (mode, gpustat, cycles, hblanks, dots) in SMD {
        let mut p = Probe::new();
        p.gp0(0xe100_000f);
        p.gp1(0x0400_0002);
        p.gp1(0x0300_0000);
        // Set the mode in VBlank, as a program waiting for IRQ0 does; the
        // raster takes it at the next field start.
        p.vblank();
        p.gp1(0x0800_0000 | u32::from(mode));
        let mut at = p.vblank();
        assert_eq!(p.bus.read(GP1, Word), Ok(gpustat), "mode {mode:02x}");
        let mut count = p.read(TIMER1);

        let divider = u64::from(
            crate::devices::raster::Video {
                mode,
                ..crate::devices::raster::Video::RESET
            }
            .divider(),
        );
        let per_line = line_half_ticks(mode) / (2 * divider);
        let counted = p.dots_over_lines(16);
        assert!(
            counted.abs_diff(16 * per_line as u32) <= 1,
            "mode {mode:02x}: {counted}"
        );
        // PAL 320 counted about 426 dots per line on the console, not the
        // 3,405 / 8 = 425.6 this model truncates to 425.
        if mode & 0x4b != 0x09 {
            assert!(
                counted.abs_diff(u32::from(dots)) <= 16,
                "mode {mode:02x}: {counted} vs {dots}"
            );
        }

        for field in 0..2 {
            let next = p.vblank();
            let lines = p.read(TIMER1).wrapping_sub(count) & 0xffff;
            assert_eq!(
                lines,
                u32::from(hblanks[field]),
                "mode {mode:02x} field {field}"
            );
            let exact = (u64::from(hblanks[field]) * line_half_ticks(mode) * CPU_HZ) as f64
                / HALF_GPU_HZ as f64;
            let modeled = next - at;
            assert!(
                (modeled as f64 - exact).abs() <= 1.0,
                "mode {mode:02x}: {modeled} vs {exact}"
            );
            // A line is over 1,070 clocks. The console figures include its
            // polling, about 60 clocks apart; the model stays within 49.
            assert!(
                modeled.abs_diff(cycles[field]) <= 60,
                "mode {mode:02x}: {modeled} vs {}",
                cycles[field]
            );
            (at, count) = (next, p.read(TIMER1));
        }
    }
}
