use super::Event::{Clocks, HBlank, VBlank};
use super::{Event, FIELD_RATE_DEN, FIELD_RATE_NUM, Raster, Video};

const CPU_HZ: u64 = 33_868_800;
const HALF_GPU_HZ: u64 = 2 * 53_693_175;
const LINE_HALF_TICKS: u64 = 6_825;

fn clocks(system: u32, dots: u32) -> Event {
    Clocks { system, dots }
}

#[derive(Debug, Default, Eq, PartialEq)]
struct Trace {
    system: u64,
    dots: u64,
    edges: Vec<(Event, u64, u64)>,
}

impl Trace {
    fn advance(&mut self, raster: &mut Raster, cycles: u32) {
        let deadline = self.system + u64::from(cycles);
        raster.advance(cycles, |event| match event {
            Clocks { system, dots } => {
                assert!(system != 0 || dots != 0);
                self.system += u64::from(system);
                self.dots += u64::from(dots);
            }
            edge => self.edges.push((edge, self.system, self.dots)),
        });
        assert_eq!(self.system, deadline);
        let half_ticks = deadline * HALF_GPU_HZ / CPU_HZ;
        let lines = half_ticks / LINE_HALF_TICKS;
        let x = half_ticks % LINE_HALF_TICKS;
        assert_eq!(self.dots, lines * 341 + x / 20);
    }
}

#[test]
fn reset_is_already_blank_and_the_first_fractional_edge_splits_system_clocks() {
    let mut raster = Raster::new(Video::RESET);
    assert_eq!(raster.line(), 0);
    assert!(raster.hblank() && raster.vblank());
    raster.advance(0, |_| panic!("unexpected reset event"));
    assert_eq!(raster.ticks_to_edge(), 323);

    let mut events = Vec::new();
    raster.advance(323, |event| events.push(event));
    assert_eq!(events, [clocks(322, 51), HBlank(false), clocks(1, 0)]);
    assert!(!raster.hblank() && raster.vblank());
}

#[test]
fn a_cpu_tick_exactly_on_a_blank_edge_is_delivered_before_the_edge() {
    let half_ticks = 235_069 * LINE_HALF_TICKS + 2 * 0xc00;
    let numerator = half_ticks * CPU_HZ;
    assert!(numerator.is_multiple_of(HALF_GPU_HZ));
    let cycle = (numerator / HALF_GPU_HZ) as u32;
    let mut raster = Raster::new(Video::RESET);
    raster.advance(cycle - 1, |_| {});
    assert_eq!(raster.line(), 210);
    assert!(!raster.hblank());
    assert_eq!(raster.ticks_to_edge(), 1);

    let mut events = Vec::new();
    raster.advance(1, |event| events.push(event));
    assert_eq!(events, [clocks(1, 0), HBlank(true)]);
    assert!(raster.hblank());
}

#[test]
fn a_field_without_scanout_delivers_every_blank_transition_at_its_absolute_clocks() {
    let mut raster = Raster::default();
    let mut trace = Trace::default();
    let budget = raster.ticks_to_field_end();
    for line in 0..263 {
        let mut check_edge = |edge: Event, x: u64| {
            let distance = raster.ticks_to_edge();
            trace.advance(&mut raster, distance - 1);
            assert!(trace.edges.is_empty());
            assert_eq!(raster.ticks_to_edge(), 1);
            trace.advance(&mut raster, 1);

            let system = (line * LINE_HALF_TICKS + 2 * x) * CPU_HZ / HALF_GPU_HZ;
            let dots = line * 341 + x / 10;
            assert_eq!(trace.edges, [(edge, system, dots)], "line {line}, x {x}");
            trace.edges.clear();
            assert_eq!(raster.line(), line as u16);
            assert_eq!(raster.hblank(), !(0x200..0xc00).contains(&x));
            assert_eq!(raster.vblank(), !(16..256).contains(&line));
        };
        if line == 16 || line == 256 {
            check_edge(VBlank(line == 256), 0);
        }
        check_edge(HBlank(false), 0x200);
        check_edge(HBlank(true), 0xc00);
    }
    let tail = budget - trace.system as u32;
    trace.advance(&mut raster, tail);
    assert!(trace.edges.is_empty());
    assert_eq!((trace.system, trace.dots), (u64::from(budget), 89_683));
    assert_eq!(raster.line(), 0);
    assert!(raster.hblank() && raster.vblank());
}

#[test]
fn dot_completions_restart_from_each_line_origin() {
    let mut raster = Raster::new(Video::RESET);
    let mut trace = Trace::default();
    for line in 0..4 {
        for x in [20, 341 * 20, LINE_HALF_TICKS] {
            let tick = ((line * LINE_HALF_TICKS + x) * CPU_HZ).div_ceil(HALF_GPU_HZ);
            let before = (tick - trace.system - 1) as u32;
            trace.advance(&mut raster, before);
            trace.advance(&mut raster, 1);
            assert_eq!(trace.dots, line * 341 + x / 20);
        }
    }
}

fn trace_and_position(mut chunk: impl FnMut(&Raster) -> u32) -> (Trace, u16, u64) {
    const CYCLES: u32 = 1_800_029;
    let mut raster = Raster::new(Video::RESET);
    let mut trace = Trace::default();
    let mut remaining = CYCLES;
    while remaining != 0 {
        let step = remaining.min(chunk(&raster));
        assert!(step > 0);
        trace.advance(&mut raster, step);
        remaining -= step;
    }
    assert_eq!(trace.system, u64::from(CYCLES));
    (trace, raster.line(), raster.x_subticks)
}

#[test]
fn boundary_and_irregular_chunks_preserve_edge_clocks_and_the_exact_position() {
    let bulk = trace_and_position(|_| u32::MAX);
    let at_boundaries = trace_and_position(|raster| {
        let distance = raster.ticks_to_edge().min(raster.ticks_to_field_end());
        (distance - 1).max(1)
    });
    assert_eq!(at_boundaries, bulk);

    let sizes = [1, 322, 7, 2_153, 29, 566_123, 13, 4_099];
    let mut chunks = sizes.into_iter().cycle();
    let irregular = trace_and_position(|_| chunks.next().unwrap());
    assert_eq!(irregular, bulk);
}

#[test]
fn field_deadlines_are_the_cumulative_ceilings_of_the_ntsc_rate() {
    let num = u64::from(FIELD_RATE_NUM);
    let den = u64::from(FIELD_RATE_DEN);
    assert_eq!((num, den), (1_431_818, 23_933));
    assert_eq!(num * LINE_HALF_TICKS * 263, den * HALF_GPU_HZ);
    let mut raster = Raster::new(Video::RESET);
    let mut ticks = 0;
    for field in 1..=1_024 {
        let budget = raster.ticks_to_field_end();
        assert!((566_120..=566_121).contains(&budget));
        ticks += u64::from(budget);
        assert_eq!(ticks, (field * CPU_HZ * den).div_ceil(num));
        raster.advance(budget - 1, |_| {});
        assert_eq!(raster.line(), 262);
        assert_eq!(raster.ticks_to_field_end(), 1);
        raster.advance(1, |_| {});
        assert_eq!(raster.line(), 0);
    }
}

fn video(mode: u8, v_range: u32) -> Video {
    Video {
        mode,
        h_range: super::H_DISPLAY_RANGE,
        v_range,
    }
}

/// A field's lines, its VBlank edges as `(line, level)` and GPUSTAT bit 13
/// at its start.
type Field = (u16, Vec<(u16, bool)>, bool);

/// Runs whole fields.
fn fields(raster: &mut Raster, count: usize) -> Vec<Field> {
    (0..count)
        .map(|_| {
            let field = raster.beam().field;
            let lines = raster.lines;
            let mut edges = Vec::new();
            let mut left = raster.ticks_to_field_end();
            while left != 0 {
                let step = raster.ticks_to_edge().min(left);
                let line = raster.line;
                raster.advance(step, |event| {
                    if let VBlank(level) = event {
                        edges.push((line + 1, level));
                    }
                });
                left -= step;
            }
            assert_eq!(raster.line, 0);
            (lines, edges, field)
        })
        .collect()
}

#[test]
fn a_mode_written_mid_field_waits_for_the_next_field_start() {
    let mut raster = Raster::new(Video::RESET);
    raster.advance(100_000, |_| {});
    raster.set_video(video(0x08, super::V_DISPLAY_RANGE));
    assert_eq!(raster.video(), Video::RESET);
    let rest = raster.ticks_to_field_end();
    raster.advance(rest, |_| {});
    assert_eq!(raster.video().mode, 0x08);
    assert_eq!(raster.field_subticks(), 314 * 6_810 * super::HALF_GPU_TICK);
    // A PAL field on the NTSC clock: 674,415.4 system clocks.
    assert!((674_415..=674_416).contains(&raster.ticks_to_field_end()));
}

#[test]
fn interlace_starts_short_alternates_and_reports_its_field_in_bit_13() {
    let mut raster = Raster::new(Video::RESET);
    raster.set_video(video(0x24, super::V_DISPLAY_RANGE));
    let seen = fields(&mut raster, 5);
    // The field in progress at the write keeps its 263 lines.
    let lines: Vec<_> = seen.iter().map(|f| (f.0, f.2)).collect();
    assert_eq!(
        lines,
        [
            (263, true),
            (262, false),
            (263, true),
            (262, false),
            (263, true)
        ]
    );
    for (_, edges, _) in &seen[1..] {
        assert_eq!(edges, &[(16, false), (256, true)]);
    }
    // Turning interlace off and on again restarts with the short field.
    raster.set_video(video(0x2c, super::V_DISPLAY_RANGE));
    raster.advance(raster.ticks_to_field_end(), |_| {});
    let pal: Vec<_> = fields(&mut raster, 2).iter().map(|f| (f.0, f.2)).collect();
    assert_eq!(pal, [(313, true), (312, false)]);
    raster.set_video(Video::RESET);
    raster.advance(raster.ticks_to_field_end(), |_| {});
    assert_eq!((raster.lines, raster.beam().field), (263, true));
    raster.set_video(video(0x2c, super::V_DISPLAY_RANGE));
    raster.advance(raster.ticks_to_field_end(), |_| {});
    assert_eq!((raster.lines, raster.beam().field), (312, false));
}

#[test]
fn vblank_follows_the_vertical_range_clamped_to_leave_one_blank_line() {
    for (v_range, lines, expected) in [
        // Y1 = 0: line 0 is active, so VBlank ends as the field starts.
        (240 << 10, 263, vec![(240, true), (263, false)]),
        (20 | (100 << 10), 263, vec![(20, false), (100, true)]),
        // Y2 past the field: only the last line stays blank.
        (16 | (1_000 << 10), 263, vec![(16, false), (262, true)]),
        (16 | (1_000 << 10), 314, vec![(16, false), (313, true)]),
        // Empty ranges never leave VBlank.
        (100 | (50 << 10), 263, vec![]),
        (0, 263, vec![]),
    ] {
        let mode = if lines == 314 { 0x08 } else { 0 };
        let mut raster = Raster::new(Video::RESET);
        raster.set_video(video(mode, v_range));
        fields(&mut raster, 1);
        // The steady state, twice: the edge into the next field counts.
        for (count, edges, _) in fields(&mut raster, 2) {
            assert_eq!((count, edges), (lines, expected.clone()), "{v_range:#x}");
        }
    }
}

#[test]
fn bit_31_parity_counts_rows_from_the_top_line_or_follows_the_480_line_field() {
    let parity = |mode: u8, v_range: u32, lines: &[u64]| {
        let mut raster = Raster::new(Video::RESET);
        raster.set_video(video(mode, v_range));
        raster.advance(raster.ticks_to_field_end(), |_| {});
        let field = raster.long;
        let line_len = raster.line_len;
        let mut now = 0;
        let rows = lines
            .iter()
            .map(|&line| {
                // The middle of the line.
                let target = (line * line_len + line_len / 2).div_ceil(super::CPU_TICK);
                raster.advance((target - now) as u32, |_| {});
                now = target;
                raster.beam().row
            })
            .collect::<Vec<_>>();
        (field, rows)
    };
    let rows = |a: &[Option<bool>]| a.to_vec();
    assert_eq!(
        parity(0, 17 | (100 << 10), &[16, 17, 18, 99, 100]),
        (
            false,
            rows(&[None, Some(false), Some(true), Some(false), None])
        )
    );
    // 480 lines: the short field shows even rows throughout.
    assert_eq!(
        parity(0x24, super::V_DISPLAY_RANGE, &[15, 16, 17, 255, 256]),
        (
            false,
            rows(&[None, Some(false), Some(false), Some(false), None])
        )
    );
    // 240-line interlace keeps per-line parity.
    assert_eq!(
        parity(0x20, super::V_DISPLAY_RANGE, &[16, 17]),
        (false, rows(&[Some(false), Some(true)]))
    );
}

#[test]
fn field_rates_and_visible_widths_follow_the_mode() {
    let rate = |mode| video(mode, super::V_DISPLAY_RANGE).field_rate();
    let ntsc = f64::from(FIELD_RATE_NUM) / f64::from(FIELD_RATE_DEN);
    assert!((rate(0) - ntsc).abs() < 1e-9);
    assert!((rate(0x24) - 59.940_05).abs() < 1e-4);
    assert!((rate(0x08) - 50.219_49).abs() < 1e-4);
    assert!((rate(0x2c) - 50.460_55).abs() < 1e-4);
    let width = |mode, x1: u32, x2: u32| {
        Video {
            mode,
            h_range: x1 | (x2 << 12),
            v_range: 0,
        }
        .width()
    };
    // The reset range, 0x200 to 0xc00, in each dot clock. The 368 mode
    // shows 2,560 / 7 + 2 = 367 dots, rounded down to 364.
    let widths: Vec<_> = [0, 1, 0x40, 2, 3].map(|m| width(m, 0x200, 0xc00)).to_vec();
    assert_eq!(widths, [256, 320, 364, 512, 640]);
    assert_eq!(width(0x40, 0x200, 0x200 + 368 * 7), 368);
    // The end of an NTSC line is 3,412 clocks, of a PAL line 3,405.
    assert_eq!(width(3, 0, 0xfff), super::MAX_WIDTH);
    assert_eq!(width(3, 0, 0xfff), 852);
    assert_eq!(width(0x0b, 0, 0xfff), 852);
    assert_eq!(width(0, 0x260, 0xc4e), 256);
    assert_eq!((width(0, 0x500, 0x500), width(0, 0x500, 0x100)), (0, 0));
}
