#[path = "../tests/support/mod.rs"]
mod support;

use cpu_r3000a::{Cpu, Step};
use std::{hint::black_box, time::Instant};
use support::Ram;

const DATA: usize = 0x100;
const ITERATIONS: u32 = 1 << 20;
const GUEST_LOOP: [(&str, u32); 7] = [
    ("guest_loop: lw $3,0($1)", 0x8c23_0000),
    ("addu $5,$5,$3", 0x00a3_2821),
    ("addiu $4,$3,3", 0x2464_0003),
    ("sw $4,0($1)", 0xac24_0000),
    ("addiu $2,$2,-1", 0x2442_ffff),
    ("bne $2,$0,guest_loop", 0x1440_fffa),
    ("addu $6,$6,$4", 0x00c4_3021),
];

fn main() {
    let mut bus = Ram::with_words(0, &GUEST_LOOP.map(|(_, word)| word));
    bus.put_words(DATA, &[7]);
    let mut cpu = Cpu::new(0);
    cpu.set_reg(1, DATA as u32);
    cpu.set_reg(2, ITERATIONS);
    cpu.set_reg(3, 0x89ab_cdef);
    cpu.set_reg(5, 0);
    cpu.set_reg(6, 0);
    let (mut cpu, mut bus) = black_box((cpu, bus));
    let retired = black_box(ITERATIONS as usize * GUEST_LOOP.len());

    let start = Instant::now();
    for n in 0..retired {
        match cpu.step(&mut bus) {
            Step::Retired => {}
            Step::Exception(code) => panic!("guest exception {code} after {n} retirements"),
            Step::Unsupported => panic!("unsupported step after {n} retirements"),
        }
    }
    let _ = black_box((&cpu, &bus));
    let seconds = start.elapsed().as_secs_f64();

    let signature = [
        cpu.pc(),
        cpu.reg(2),
        cpu.reg(3),
        cpu.reg(4),
        cpu.reg(5),
        cpu.reg(6),
        u32::from_le_bytes(bus.bytes[DATA..DATA + 4].try_into().unwrap()),
    ];
    let expected = [
        0x1c,
        0,
        0x0030_0004,
        0x0030_0007,
        0x89d3_cdeb,
        0x0088_0000,
        0x0030_0007,
    ];
    assert_eq!(
        signature, expected,
        "unexpected [PC, r2, r3, r4, r5, r6, data]"
    );
    let rate = retired as f64 / seconds / 1_000_000.0;
    println!("Desktop R3000A interpreter: {retired} retired guest instructions in {seconds:.6} s");
    println!("{rate:.2} million guest instructions/s; signature {signature:08x?}");
    println!("Host interpreter throughput only; not guest cycles or game/device speed.");
}
