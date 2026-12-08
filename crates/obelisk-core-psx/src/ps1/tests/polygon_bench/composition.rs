use super::{Gpu, Instant, ORIGIN, black_box, submit, xy};
use std::time::Duration;

const TILE: usize = 32;
const COVERED: u32 = (TILE * TILE) as u32;
const SOURCE_X: usize = 512;
const SOURCE_Y: usize = 256;
const PAGE: u32 = ((2 << 7) | ((SOURCE_Y / 256) << 4) | (SOURCE_X / 64)) as u32; // ABR 0
const BACKGROUND: [u32; 3] = [13, 16, 21]; // odd and even RGB555 channels for half-add

fn texel(u: usize, v: usize) -> u32 {
    // Every sample is drawable and has STP set: the blend cases really blend 1,024 pixels.
    (0x8000 | u | (v << 5) | ((u ^ v) << 10)) as u32
}

fn light(u: usize, v: usize) -> [u32; 3] {
    let (u, v) = (u as u32, v as u32);
    [51 + 2 * u, 111 - 2 * v, 59 + u + v]
}

fn rgb24([r, g, b]: [u32; 3]) -> u32 {
    r | (g << 8) | (b << 16)
}

fn prepare(gpu: &mut Gpu) {
    let last = (ORIGIN + TILE - 1) as u32;
    let setup = [
        0xe300_0000,
        0xe400_0000 | (last << 10) | last,
        0xe100_0200 | PAGE, // dither on for every case; raw ignores it
        0xa000_0000,
        xy(SOURCE_X, SOURCE_Y),
        xy(TILE, TILE),
    ];
    assert_eq!(submit(gpu, &setup), 0);
    for v in 0..TILE {
        for u in (0..TILE).step_by(2) {
            assert_eq!(gpu.write_now(texel(u, v) | (texel(u + 1, v) << 16)), Ok(0));
        }
    }
}

fn quad(opcode: u8) -> Vec<u32> {
    let mut packet = Vec::with_capacity(12);
    for (i, (u, v)) in [(0, 0), (TILE, 0), (0, TILE), (TILE, TILE)]
        .into_iter()
        .enumerate()
    {
        if i == 0 {
            packet.push((u32::from(opcode) << 24) | rgb24(light(0, 0)));
        } else if opcode & 0x10 != 0 {
            packet.push(rgb24(light(u, v)));
        }
        packet.push(xy(ORIGIN + u, ORIGIN + v));
        let uv = (u | (v << 8)) as u32;
        packet.push(if i == 1 { (PAGE << 16) | uv } else { uv });
    }
    packet
}

fn expected(opcode: u8, u: usize, v: usize) -> u32 {
    let texel = texel(u, v);
    if opcode & 1 != 0 {
        return texel;
    }
    // Both triangles have the same integer-slope color and UV planes, so no
    // rasterizer is needed for this oracle. Dither is indexed at destination XY.
    let light = if opcode & 0x10 != 0 {
        light(u, v)
    } else {
        light(0, 0)
    };
    const DITHER: [[i32; 4]; 4] = [
        [-4, 0, -3, 1],
        [2, -2, 3, -1],
        [-3, 1, -4, 0],
        [3, -1, 2, -2],
    ];
    let d = DITHER[(ORIGIN + v) % 4][(ORIGIN + u) % 4];
    let mut packed = 0x8000;
    for (i, tint) in light.into_iter().enumerate() {
        let shift = 5 * i;
        let product = ((texel >> shift) & 31) * tint;
        let foreground = ((product / 16) as i32 + d).clamp(0, 255) as u32 / 8;
        let channel = if opcode & 2 != 0 {
            BACKGROUND[i].midpoint(foreground)
        } else {
            foreground
        };
        packed |= channel << shift;
    }
    packed
}

#[test]
#[ignore = "cargo test --release --locked --offline -p obelisk-core-psx --lib desktop_composition_microbenchmark -- --ignored --nocapture --test-threads=1"]
fn desktop_composition_microbenchmark() {
    const WARMUPS: u32 = 8;
    const REPETITIONS: u32 = 2048;
    let origin = xy(ORIGIN, ORIGIN);
    let size = xy(TILE, TILE);
    let restore = [
        0x0200_0000 | rgb24(BACKGROUND.map(|c| c << 3)),
        origin,
        size,
    ];
    println!(
        "Desktop GP0 direct-color quads on {}-{}: {WARMUPS} priming and {REPETITIONS} timed {TILE}x{TILE} quads per case, {COVERED} covered pixels each. Host GP0 submission + raster only; texture upload, destination restore and GPUREAD excluded. Not PS1 timing or presentation.",
        std::env::consts::ARCH,
        std::env::consts::OS
    );
    for (name, opcode) in [
        ("raw opaque", 0x2d),
        ("flat modulated + dither", 0x2c),
        ("Gouraud modulated + dither", 0x3c),
        ("flat modulated + dither + half-add", 0x2e),
        ("Gouraud modulated + dither + half-add", 0x3e),
    ] {
        let mut gpu = Gpu::new().unwrap();
        prepare(&mut gpu);
        let packet = quad(opcode);
        let mut elapsed = Duration::ZERO;
        for i in 0..WARMUPS + REPETITIONS {
            // GP0 fill does not invalidate texels. Give every case the same warm
            // source and fresh base; never blend against the preceding repetition.
            assert_eq!(submit(&mut gpu, &restore), COVERED);
            let start = Instant::now();
            let work = submit(black_box(&mut gpu), black_box(&packet));
            let _ = black_box(&gpu);
            let duration = start.elapsed();
            if i >= WARMUPS {
                elapsed += duration;
            }
            assert_eq!(work, COVERED);
        }
        assert_eq!(submit(&mut gpu, &[0xc000_0000, origin, size]), 0);
        for v in 0..TILE {
            for u in (0..TILE).step_by(2) {
                let pair = expected(opcode, u, v) | (expected(opcode, u + 1, v) << 16);
                assert_eq!(gpu.read_gp0().unwrap(), pair, "{name} at ({u},{v})");
            }
        }
        let ns = elapsed.as_secs_f64() * 1e9 / f64::from(REPETITIONS);
        println!(
            "{name}: {elapsed:?}, {ns:.2} host ns/quad, {:.2} host ns/covered pixel",
            ns / f64::from(COVERED)
        );
    }
}
