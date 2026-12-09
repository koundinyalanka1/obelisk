mod support;

use cpu_r3000a::{Cpu, Step};
use emu_common::state::{State, Stream};
use support::Ram;

fn snapshot(cpu: &mut Cpu) -> [u8; 256] {
    let mut bytes = [0; 256];
    cpu.state(&mut Stream::Write(&mut bytes)).unwrap();
    bytes
}

// Interrupt after each possible prefix. The serialized CPU includes delayed
// loads, the next PC, branch state and COP0's exception return registers.
fn compare_prefixes(program: &[u32], retired: u32) {
    for budget in 0..=retired {
        let machine = || {
            let mut ram = Ram::with_words(4, program);
            ram.put_words(0, &[0x4081_6000]); // mtc0 r1,Status
            ram.put_words(0x100, &[0xdead_beef]);
            let mut cpu = Cpu::new(0);
            cpu.set_reg(1, 0x401); // enable external interrupts
            assert_eq!(cpu.step(&mut ram), Step::Retired);
            (cpu, ram)
        };
        let (mut batched, mut ram) = machine();
        let (mut scalar, mut reference) = machine();
        assert_eq!(batched.run_plain(&mut ram, budget), budget);
        for _ in 0..budget {
            assert_eq!(scalar.step(&mut reference), Step::Retired);
        }
        assert_eq!(snapshot(&mut batched), snapshot(&mut scalar), "{budget}");
        assert_eq!(ram.bytes, reference.bytes);
        batched.set_external_irq(true);
        scalar.set_external_irq(true);
        assert_eq!(batched.run_plain(&mut ram, 2), 0);
        assert_eq!(batched.step(&mut ram), Step::Exception(0));
        assert_eq!(scalar.step(&mut reference), Step::Exception(0));
        assert_eq!(snapshot(&mut batched), snapshot(&mut scalar), "{budget}");
    }
}

#[test]
fn constant_construction_matches_single_steps_at_every_interrupt_boundary() {
    for load_reg in [0, 2, 3] {
        for upper_reg in [0, 2, 3] {
            for dest in [0, 2, 3] {
                let program = [
                    0x8c00_0100 | (load_reg << 16),  // lw from 0x100
                    0x3c00_8000 | (upper_reg << 16), // lui upper,0x8000
                    0x2400_8000 | (upper_reg << 21) | (dest << 16),
                ];
                compare_prefixes(&program, 3);
            }
        }
    }

    compare_prefixes(
        &[
            0x1000_0002, // branch over the break
            0x3c02_ffff, // lui r2,0xffff in the delay slot
            0x0000_000d,
            0x2443_ffff, // addiu r3,r2,-1 at the target
        ],
        3,
    );
}

#[test]
fn no_op_retires_loads_and_branch_delay_slots_at_their_own_boundaries() {
    compare_prefixes(
        &[
            0x8c02_0100, // lw r2,0x100(zero)
            0,
            0x1040_0002, // beq r2,zero (untaken)
            0,
            0x1440_0002, // bne r2,zero (taken)
            0,
            0x0000_000d,
            0x0040_1821, // addu r3,r2,zero
        ],
        7,
    );
}

#[test]
#[ignore = "serial host throughput benchmark"]
fn benchmark_instruction_pairs() {
    use std::{hint::black_box, time::Instant};

    // Each four-instruction loop consumes the result in the branch delay slot.
    for (name, pair) in [
        ("lui+addiu", [0x3c02_7fff, 0x2443_ffff]),
        ("lw+nop", [0x8c03_0100, 0]),
    ] {
        let words = [pair[0], pair[1], 0x1000_fffd, 0x0083_2021];
        let mut ram = Ram::with_words(0, &words);
        ram.put_words(0x100, &[0x7ffe_ffff]);
        let mut cpu = Cpu::new(0);
        let budget = black_box(251); // split pairs and branch delay slots
        let batches = 32_768;
        let start = Instant::now();
        for _ in 0..batches {
            assert_eq!(cpu.run_plain(&mut ram, budget), budget);
        }
        let elapsed = start.elapsed();
        let instructions = budget * batches;
        assert_eq!(cpu.pc(), 0);
        assert_eq!(cpu.reg(4), 0x7ffe_ffff_u32.wrapping_mul(instructions / 4));
        println!(
            "{name}: {:.2} ns/guest instruction over {instructions} instructions",
            elapsed.as_secs_f64() * 1e9 / f64::from(instructions)
        );
    }
}
