use super::{Gpu, HEIGHT, Instant, ORIGIN, WIDTH, black_box, submit, xy};
use std::time::Duration;

const TILE: usize = 32;
const COVERED: u32 = (TILE * TILE) as u32;
const SOURCE_X: usize = 512;
const SOURCE_Y: usize = 256;
const CLUT_X: [usize; 2] = [0, 256];
const CLUT_Y: usize = 320;
const DEST_X: [usize; 2] = [ORIGIN, ORIGIN + 2 * TILE];

fn index(bits: usize, u: usize, v: usize) -> u32 {
    ((u + 17 * v) & ((1 << bits) - 1)) as u32
}

fn color(index: u32, alternate: bool) -> u32 {
    // Both palettes are opaque, including the first palette's STP-only black at index zero.
    if alternate {
        0x7fff - index
    } else {
        0x8000 | index
    }
}

fn prepare(gpu: &mut Gpu, bits: usize) {
    let setup = [
        0xe300_0000,
        0xe400_0000 | (((HEIGHT - 1) as u32) << 10) | (WIDTH - 1) as u32,
        0xa000_0000,
        xy(SOURCE_X, SOURCE_Y),
        xy(TILE * bits / 16, TILE),
    ];
    assert_eq!(submit(gpu, &setup), 0);
    let lanes = 32 / bits;
    for v in 0..TILE {
        for u in (0..TILE).step_by(lanes) {
            let packed = (0..lanes).fold(0, |word, lane| {
                word | (index(bits, u + lane, v) << (lane * bits))
            });
            assert_eq!(gpu.write_now(packed).unwrap(), 0);
        }
    }
    for (p, x) in CLUT_X.into_iter().enumerate() {
        let entries = 1 << bits;
        assert_eq!(
            submit(gpu, &[0xa000_0000, xy(x, CLUT_Y), xy(entries, 1)]),
            0
        );
        for i in (0..entries as u32).step_by(2) {
            let pair = color(i, p != 0) | (color(i + 1, p != 0) << 16);
            assert_eq!(gpu.write_now(pair).unwrap(), 0);
        }
    }
}

fn quad(bits: usize, x: usize, alternate: bool) -> [u32; 9] {
    let clut = ((CLUT_Y << 6) | (CLUT_X[usize::from(alternate)] / 16)) as u32;
    let page = ((usize::from(bits == 8) << 7) | ((SOURCE_Y / 256) << 4) | (SOURCE_X / 64)) as u32;
    let side = TILE as u32;
    [
        0x2d00_0000,
        xy(x, ORIGIN),
        clut << 16,
        xy(x + TILE, ORIGIN),
        (page << 16) | side,
        xy(x, ORIGIN + TILE),
        side << 8,
        xy(x + TILE, ORIGIN + TILE),
        (side << 8) | side,
    ]
}

fn check_tile(gpu: &mut Gpu, bits: usize, x: usize, alternate: bool, case: &str) {
    assert_eq!(
        submit(gpu, &[0xc000_0000, xy(x, ORIGIN), xy(TILE, TILE)]),
        0
    );
    for v in 0..TILE {
        for u in (0..TILE).step_by(2) {
            let low = color(index(bits, u, v), alternate);
            let high = color(index(bits, u + 1, v), alternate);
            assert_eq!(
                gpu.read_gp0().unwrap(),
                low | (high << 16),
                "{bits}-bit {case} at ({}, {})",
                x + u,
                ORIGIN + v
            );
        }
    }
}

#[test]
#[ignore = "cargo test --release --locked --offline -p obelisk-core-psx --lib desktop_indexed_texture_microbenchmark -- --ignored --nocapture --test-threads=1"]
fn desktop_indexed_texture_microbenchmark() {
    const WARMUPS: u32 = 8;
    const REPETITIONS: u32 = 2048;
    println!(
        "Desktop GP0(2Dh) raw indexed quads on {}-{}: {WARMUPS} priming and {REPETITIONS} measured {TILE}x{TILE} quads per case. Host packet submission + raster only; source/CLUT setup, GP0(01h) issuance and GPUREAD verification excluded.",
        std::env::consts::ARCH,
        std::env::consts::OS
    );
    for bits in [4, 8] {
        for (case, clear, switch) in [
            ("warm same CLUT", false, false),
            ("after GP0(01h)", true, false),
            ("alternate CLUT", false, true),
        ] {
            let mut gpu = Gpu::new().unwrap();
            prepare(&mut gpu, bits);
            let primer = quad(bits, ORIGIN + 4 * TILE, false);
            for _ in 0..WARMUPS {
                assert_eq!(submit(&mut gpu, &primer), COVERED);
            }
            // Every case alternates the same two destinations. Only the switch case changes
            // selector: after priming A, every measured draw selects the other CLUT (B,A,...).
            let draws = [quad(bits, DEST_X[0], switch), quad(bits, DEST_X[1], false)];
            let mut elapsed = Duration::ZERO;
            for n in 0..REPETITIONS {
                let draw = &draws[(n & 1) as usize];
                if clear {
                    assert_eq!(gpu.write_now(0x0100_0000).unwrap(), 0);
                }
                let start = Instant::now();
                let covered = submit(black_box(&mut gpu), black_box(draw));
                let _ = black_box(&gpu);
                elapsed += start.elapsed();
                assert_eq!(covered, COVERED);
            }
            // GPUREAD can invalidate the texel cache; preserve both witnesses until timing ends.
            check_tile(&mut gpu, bits, DEST_X[0], switch, case);
            check_tile(&mut gpu, bits, DEST_X[1], false, case);
            let ns = elapsed.as_secs_f64() * 1e9 / f64::from(REPETITIONS);
            println!(
                "{bits}-bit {case}: {elapsed:?}, {ns:.2} host ns/quad, {:.2} host ns/covered pixel",
                ns / f64::from(COVERED)
            );
        }
    }
}
