use super::Event::{Clocks, HBlank, VBlank};
use super::{Event, FIELD_RATE_DEN, FIELD_RATE_NUM, Raster};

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
    let mut raster = Raster::new();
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
    let mut raster = Raster::new();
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
    let mut raster = Raster::new();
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
    let mut raster = Raster::new();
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
    let mut raster = Raster::new();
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
