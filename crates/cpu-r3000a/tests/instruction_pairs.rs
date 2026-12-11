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
fn dependent_word_load_matches_single_steps_through_the_load_delay() {
    for dest in [0, 2, 3] {
        compare_prefixes(
            &[
                0x8c02_0100,                // an earlier load to the address register
                0x3c02_a000,                // lui r2,0xa000
                0x8c40_0100 | (dest << 16), // lw dest,0x100(r2)
                (dest << 21) | 0x2021,      // copy dest during the load delay
                (dest << 21) | 0x2821,      // copy dest after it retires
            ],
            5,
        );
    }
}

#[test]
fn word_stores_sample_the_register_before_the_delayed_load_retires() {
    compare_prefixes(
        &[
            0x3c02_a000, // uncached RAM alias
            0x8c43_0100, // lw r3,0x100(r2)
            0xac43_0104, // store the old r3
            0xac43_0108, // store the loaded r3
            0xac40_0100, // clear the original word
            0x8c40_0108, // discard the nonzero word
        ],
        6,
    );
}

#[test]
fn word_load_faults_and_cache_modes_stop_at_the_original_pc() {
    for (status, upper, offset, exception) in [
        (0, 0x8000, 1, Step::Exception(4)),           // unaligned RAM
        (2, 0x8000, 0, Step::Exception(4)),           // privileged address
        (0, 0x1f80, 0x1100, Step::Exception(7)),      // outside the test RAM
        (1 << 16, 0, 0x100, Step::Unsupported),       // isolated cache
        (2 | (1 << 25), 0, 0x100, Step::Unsupported), // reverse-endian user mode
    ] {
        let words = [
            0x4081_6000, // mtc0 r1,Status
            0x3c02_0000 | upper,
            0x8c43_0000 | offset,
        ];
        let machine = || {
            let mut cpu = Cpu::new(0);
            let mut ram = Ram::with_words(0, &words);
            cpu.set_reg(1, status);
            assert_eq!(cpu.step(&mut ram), Step::Retired);
            (cpu, ram)
        };
        let (mut fast, mut ram) = machine();
        let (mut scalar, mut reference) = machine();
        assert_eq!(fast.run_plain(&mut ram, 2), 1);
        assert_eq!(scalar.step(&mut reference), Step::Retired);
        assert_eq!(fast.pc(), 8);
        assert_eq!(snapshot(&mut fast), snapshot(&mut scalar));
        assert_eq!(fast.step(&mut ram), exception);
        assert_eq!(scalar.step(&mut reference), exception);
        assert_eq!(snapshot(&mut fast), snapshot(&mut scalar));
    }
}

#[test]
fn unaligned_word_transfer_in_a_delay_slot_preserves_epc_and_bd() {
    for (word, code) in [(0x8c43_0001, 4), (0xac43_0001, 5)] {
        let words = [
            0x3c02_8000, // lui r2,0x8000
            0x1000_0002, // taken branch
            word,        // lw or sw r3,1(r2)
        ];
        let (mut cpu, mut ram) = (Cpu::new(0), Ram::with_words(0, &words));
        let (mut scalar, mut reference) = (Cpu::new(0), Ram::with_words(0, &words));
        assert_eq!(cpu.run_plain(&mut ram, 3), 2);
        assert_eq!(scalar.step(&mut reference), Step::Retired);
        assert_eq!(scalar.step(&mut reference), Step::Retired);
        assert_eq!(cpu.step(&mut ram), Step::Exception(code));
        assert_eq!(scalar.step(&mut reference), Step::Exception(code));
        assert_eq!(cpu.cp0(14), 4); // EPC points to the branch
        assert_ne!(cpu.cp0(13) >> 31, 0);
        assert_eq!(snapshot(&mut cpu), snapshot(&mut scalar));
        assert_eq!(ram.bytes, reference.bytes);
    }
}

#[test]
#[ignore = "serial host throughput benchmark"]
fn benchmark_instruction_pairs() {
    use std::{hint::black_box, time::Instant};

    // Each four-instruction loop consumes the result in the branch delay slot.
    for (name, pair) in [
        ("lui+addiu", [0x3c02_7fff, 0x2443_ffff]),
        ("lui+lw", [0x3c02_a000, 0x8c43_0100]),
        ("sw+lw", [0xac01_0100, 0x8c03_0100]),
        ("lw+nop", [0x8c03_0100, 0]),
    ] {
        let words = [pair[0], pair[1], 0x1000_fffd, 0x0083_2021];
        let mut ram = Ram::with_words(0, &words);
        ram.put_words(0x100, &[0x7ffe_ffff]);
        let mut cpu = Cpu::new(0);
        cpu.set_reg(1, 0x7ffe_ffff);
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

#[test]
fn counted_ram_loops_match_scalar_at_guard_wrap_and_interrupt_boundaries() {
    for (increment, initial, stop) in [
        (1, 0xffff_fff8, 9),
        (0xffff, 5, 0xffff_fff2),
        (1, 80, 10_000),
    ] {
        let program = [
            0x408a_6000, // mtc0 r10, Status
            0x8c27_0000,
            0,                       // lw r7, 0(r1) and its delay
            0x24e7_0000 | increment, // addiu r7,r7,step
            0xac47_0000,             // sw via another alias
            0x10e3_0004,
            0,           // beq r7,r3,exit
            0x2407_0000, // discard the transient value
            0x1000_fff8,
            0, // return to the load
            0x1000_ffff,
            0, // exit
        ];
        let machine = || {
            let mut ram = Ram::with_words(0, &program);
            ram.put_words(256, &[initial]);
            let mut cpu = Cpu::new(0);
            cpu.set_reg(1, 0x100);
            cpu.set_reg(2, 0xa000_0100);
            cpu.set_reg(3, stop);
            cpu.set_reg(10, 0x401);
            assert_eq!(cpu.step(&mut ram), Step::Retired);
            (cpu, ram)
        };
        for budget in 0..=320 {
            let (mut batch, mut mem) = machine();
            let (mut scalar, mut reference) = machine();
            assert_eq!(batch.run_plain(&mut mem, budget), budget);
            for _ in 0..budget {
                assert_eq!(scalar.step(&mut reference), Step::Retired);
            }
            if cfg!(feature = "counted-ram-loops") && budget == 320 && stop == 10_000 {
                assert!(
                    mem.fetches.get() < 80,
                    "expected to summarize a changing RAM loop"
                );
            }
            assert_eq!(snapshot(&mut batch), snapshot(&mut scalar));
            assert_eq!(mem.bytes, reference.bytes);
            batch.set_external_irq(true);
            scalar.set_external_irq(true);
            assert_eq!(batch.step(&mut mem), Step::Exception(0));
            assert_eq!(scalar.step(&mut reference), Step::Exception(0));
            assert_eq!(snapshot(&mut batch), snapshot(&mut scalar));
        }
    }
}

#[test]
fn a_store_through_a_ram_mirror_can_change_the_loop_instruction() {
    let program = [
        0x8c27_0000,
        0,           // load the instruction at offset 16
        0x24e7_0001, // increment its immediate
        0xac47_0000, // store through a different RAM alias
        0x2406_0001, // addiu r6,zero,1 (rewritten each lap)
        0x10c3_0005,
        0, // exit when the modified immediate reaches r3
        0x2406_0000,
        0x2407_0000,
        0x1000_fff6,
        0, // back to the load
        0x1000_ffff,
        0,
    ];
    let machine = || {
        let mut cpu = Cpu::new(0);
        cpu.set_reg(1, 16);
        cpu.set_reg(2, 0x8000_0010);
        cpu.set_reg(3, 8);
        (cpu, Ram::with_words(0, &program))
    };
    let (mut batch, mut mem) = machine();
    let (mut scalar, mut reference) = machine();
    assert_eq!(batch.run_plain(&mut mem, 300), 300);
    for _ in 0..300 {
        assert_eq!(scalar.step(&mut reference), Step::Retired);
    }
    assert_eq!(batch.reg(6), 8);
    assert_eq!(mem.bytes, reference.bytes);
    assert_eq!(snapshot(&mut batch), snapshot(&mut scalar));
}
