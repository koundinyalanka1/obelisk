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
fn forward_branches_consume_each_live_delay_slot_once() {
    for branch in [0x1000_0002, 0x1400_0002] {
        // beq / bne r0,r0
        for slot in [0, 0x2403_0007, 0x8c03_0100, 0xac03_0104, 0x1000_0003] {
            let program = [branch, slot, 0x2464_0001, 0x2465_0002, 0, 0, 0];
            compare_prefixes(&program, 4);
            for budget in 1..=3 {
                let mut cpu = Cpu::new(0);
                let mut ram = Ram::with_words(0, &program);
                assert_eq!(cpu.run_plain(&mut ram, budget), budget);
                assert_eq!(ram.fetches.get(), budget as usize);
            }
        }
    }
}

#[test]
fn a_delay_slot_is_refetched_after_a_deadline_and_handed_to_scalar_on_fault() {
    let mut cpu = Cpu::new(0);
    let mut ram = Ram::with_words(0, &[0x1000_0002, 0x2403_0007]);
    assert_eq!(cpu.run_plain(&mut ram, 1), 1);
    assert_eq!(ram.fetches.get(), 1);
    ram.put_words(4, &[0x0000_000d]); // break
    assert_eq!(cpu.run_plain_until_scalar(&mut ram, 2), (0, Some(13)));
    assert_eq!(cpu.pc(), 4);
    assert_eq!(ram.fetches.get(), 2);

    let mut cpu = Cpu::new(0);
    ram.fetches.set(0);
    assert_eq!(cpu.run_plain_until_scalar(&mut ram, 2), (1, Some(13)));
    assert_eq!(ram.fetches.get(), 2);
}

#[test]
fn load_slots_share_one_fetch_and_stop_before_faults_or_rewritten_code() {
    for slot in [
        0,           // nop
        0x2464_0001, // addiu r4,r3,1 sees the old r3
        0x8c03_0104, // another load into the same register
        0xac03_0104, // store the old r3
        0x1000_0002, // branch with its own delay slot
    ] {
        let program = [0x8c03_0100, slot, 0x2465_0002, 0, 0];
        compare_prefixes(&program, 4);
        let mut cpu = Cpu::new(0);
        let mut ram = Ram::with_words(0, &program);
        assert_eq!(cpu.run_plain(&mut ram, 2), 2);
        assert_eq!(ram.fetches.get(), 2);
    }

    let mut ram = Ram::with_words(0, &[0x8c03_0100, 0, 0]);
    ram.put_words(0x100, &[42]);
    let mut cpu = Cpu::new(0);
    assert_eq!(cpu.run_plain(&mut ram, 1), 1);
    assert_eq!(cpu.reg(3), 0);
    assert_eq!(ram.fetches.get(), 1);
    ram.put_words(4, &[0x2464_0007]); // changed during the device turn
    assert_eq!(cpu.run_plain(&mut ram, 1), 1);
    assert_eq!((cpu.reg(3), cpu.reg(4)), (42, 7));

    let mut cpu = Cpu::new(0);
    ram.put_words(4, &[0x0000_000d]); // break in the load delay slot
    ram.fetches.set(0);
    assert_eq!(cpu.run_plain_until_scalar(&mut ram, 2), (1, Some(13)));
    assert_eq!(ram.fetches.get(), 2);
    assert_eq!(cpu.reg(3), 0);
    assert_eq!(cpu.step(&mut ram), Step::Exception(9));
    assert_eq!(cpu.reg(3), 42);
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
fn restoring_a_warm_cpu_uses_the_current_word_for_every_integer_opcode() {
    let mut burst = Cpu::new(0);
    burst.set_reg(1, 0x8000_001f);
    burst.set_reg(2, 3);
    let start = snapshot(&mut burst);
    let mut mem = Ram::with_words(0, &[]);
    let operands = (1 << 21) | (2 << 16) | (3 << 11);
    // Restore over the same CPU repeatedly. The visible guest state and
    // the instruction bytes are the only inputs, even for a faulting word.
    for word in (0..64)
        .map(|function| operands | function)
        .chain((1..16).map(|op| (op << 26) | operands | 0x8001))
        .chain([0, 0x2402_0001, 0x2402_0002, 0x2422_0002, 0x2423_0002])
    {
        mem.put_words(0, &[word]);
        for _ in 0..2 {
            let mut scalar = Cpu::new(0);
            for cpu in [&mut burst, &mut scalar] {
                cpu.state(&mut Stream::Read(&start)).unwrap();
            }
            let reference = scalar.step(&mut mem);
            let (ran, fetched) = burst.run_plain_until_scalar(&mut mem, 1);
            if reference == Step::Retired {
                assert_eq!((ran, fetched), (1, None));
            } else {
                assert_eq!((ran, fetched), (0, Some(word)));
                assert_eq!(snapshot(&mut burst), start);
                assert_eq!(burst.step(&mut mem), reference);
            }
            assert_eq!(snapshot(&mut burst), snapshot(&mut scalar), "{word:#010x}");
        }
    }
}

#[test]
fn jump_after_a_long_prefix_checks_target_alignment_and_privilege() {
    for user in [false, true] {
        for target in [0x100, 0x102, 0x8000_0100, 0xa000_0100, 0x8000_0101] {
            let make = || {
                let mut mem = Ram::with_words(0, &[0x4081_6000]); // mtc0 r1,Status
                // Reach the jump after the optional 16-instruction period check.
                mem.put_words(0x44, &[0x0060_0008, 0x8c02_00f0]); // jr r3; lw r2,0xf0(zero)
                mem.put_words(0xf0, &[23]);
                mem.put_words(0x100, &[0x2444_0001]); // addiu r4,r2,1 in the load delay
                let mut cpu = Cpu::new(0);
                cpu.set_reg(1, u32::from(user) << 1);
                cpu.set_reg(3, target);
                assert_eq!(cpu.step(&mut mem), Step::Retired);
                (cpu, mem)
            };
            for budget in [21, 64] {
                let (mut burst, mut bus) = make();
                let (mut scalar, mut reference) = make();
                let fault = target & 3 != 0 || (user && target >= 0x8000_0000);
                let retired = if fault { 18 } else { budget };
                assert_eq!(
                    burst.run_plain_until_scalar(&mut bus, budget),
                    (retired, None)
                );
                for _ in 0..retired {
                    assert_eq!(scalar.step(&mut reference), Step::Retired);
                }
                assert_eq!(snapshot(&mut burst), snapshot(&mut scalar));
                if fault {
                    assert_eq!(burst.pc(), target);
                    assert_eq!(burst.step(&mut bus), Step::Exception(4));
                    assert_eq!(scalar.step(&mut reference), Step::Exception(4));
                    assert_eq!(snapshot(&mut burst), snapshot(&mut scalar));
                } else {
                    assert_eq!(burst.reg(4), 1);
                    assert_eq!(burst.reg(2), 23);
                }
            }
        }
    }
}

#[test]
fn read_only_loop_with_a_useful_delay_slot_respects_every_deadline() {
    let poll = [
        0x8c02_0100, // lw r2,0x100(zero)
        0,
        0x1440_fffd, // bne r2,zero,poll
        0x2403_0017, // addiu r3,zero,23 in the branch delay slot
    ];
    compare_prefixes(&poll, 192);
    // Repeating the PC alone is insufficient if a register is changing.
    let mut changing = poll;
    changing[3] = 0x2463_0001; // addiu r3,r3,1
    compare_prefixes(&changing, 192);

    for phase in 0..4 {
        let mut cpu = Cpu::new(0);
        let mut mem = Ram::with_words(0, &poll);
        mem.put_words(0x100, &[1]);
        for _ in 0..4 + phase {
            assert_eq!(cpu.step(&mut mem), Step::Retired);
        }
        mem.fetches.set(0);
        assert_eq!(cpu.run_plain(&mut mem, 320), 320);
        assert_eq!(cpu.pc(), phase * 4);
        assert_eq!(cpu.reg(3), 23);
        assert!(mem.fetches.get() < 32, "missed a stable polling loop");

        // The next grant must observe new RAM, including a load already in flight.
        mem.put_words(0x100, &[0]);
        for _ in 0..8 {
            if cpu.pc() == 16 {
                break;
            }
            assert_eq!(cpu.run_plain(&mut mem, 1), 1);
        }
        assert_eq!(cpu.pc(), 16);
        assert_eq!(cpu.reg(2), 0);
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
            if budget == 320 && stop == 10_000 {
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

#[test]
fn special_decode_observes_an_in_burst_store_and_a_changed_delay_slot() {
    // Initially OR r3,r1,r2. A guest store replaces that word with SUBU
    // and another store replaces the branch delay slot with a NOP.
    let program = [
        0x0022_1825, // or r3,r1,r2
        0xac04_0000, // sw r4,0(zero)
        0x14a0_fffd, // bne r5,zero,0
        0x24a5_ffff, // addiu r5,r5,-1
        0xac00_000c, // sw zero,12(zero)
        0x1000_fffa, // b 0
        0,
    ];
    for budget in [
        1, 3, 4, 5, 8, 11, 12, 17, 47, 48, 65, 96, 191, 192, 193, 384,
    ] {
        let machine = || {
            let mut cpu = Cpu::new(0);
            cpu.set_reg(1, 15);
            cpu.set_reg(2, 4);
            cpu.set_reg(4, 0x0022_1823);
            cpu.set_reg(5, 1);
            (cpu, Ram::with_words(0, &program))
        };
        let (mut batched, mut ram) = machine();
        let (mut scalar, mut reference) = machine();
        assert_eq!(batched.run_plain(&mut ram, budget), budget);
        for _ in 0..budget {
            assert_eq!(scalar.step(&mut reference), Step::Retired);
        }
        assert_eq!(batched.reg(3), if budget >= 5 { 11 } else { 15 });
        assert_eq!(ram.bytes, reference.bytes);
        assert_eq!(snapshot(&mut batched), snapshot(&mut scalar), "{budget}");
    }
}

#[test]
fn colliding_special_words_use_their_own_registers_and_function() {
    // Both SPECIAL words fold to index 142. Each must replace the other.
    compare_prefixes(
        &[
            0x2402_0123, // addiu r2,zero,0x123
            0x2403_0005, // addiu r3,zero,5
            0x2407_0001, // addiu r7,zero,1
            0x0063_3823, // subu r7,r3,r3
            0x0043_1027, // nor r2,r2,r3
            0x0063_3823, // subu r7,r3,r3
        ],
        6,
    );
}

#[test]
fn direct_and_cached_register_ops_preserve_load_and_branch_delays() {
    for rd in [0, 2, 3, 31] {
        for shift in [0, 1, 31] {
            for function in [0x00, 0x02, 0x03, 0x21, 0x23, 0x25] {
                let fields = if function < 4 { shift << 6 } else { 3 << 21 };
                let op = fields | (2 << 16) | (rd << 11) | function;
                compare_prefixes(
                    &[
                        0x2402_8001, // seed negative r2
                        0x2403_0007, // seed r3
                        0x8c02_0100, // load into a source, possibly the destination
                        op,
                        0x1000_0002, // take the branch with the same op in its delay slot
                        op,
                        0x0000_000d,
                        0x0043_2021, // addu r4,r2,r3
                    ],
                    6,
                );
            }
        }
    }
}

#[test]
fn consecutive_loads_and_empty_slots_match_each_interrupt_boundary() {
    for first in [0, 2, 3] {
        for second in [0, 2, 3] {
            for opcode in [0x20, 0x21, 0x22, 0x23, 0x24, 0x25, 0x26] {
                compare_prefixes(
                    &[
                        0x8c00_0104 | (first << 16),
                        (opcode << 26) | (second << 16) | 0x100,
                        0,
                        0x0043_2021, // addu r4,r2,r3
                    ],
                    4,
                );
            }
        }
    }
    compare_prefixes(
        &[
            0x1000_0002, // taken branch
            0x8c02_0100, // load in delay slot
            0x0000_000d, // skipped break
            0,           // NOP at branch target
            0x2443_0001,
        ],
        4,
    );
}

#[test]
fn immediate_bits_never_select_a_special_destination_or_function() {
    // In a SPECIAL word the upper five immediate bits would select rd and
    // the lower six would select the function. Sweep both while alternating
    // a cached XOR with signed and unsigned immediates on the same CPU.
    let mut cpu = Cpu::new(0);
    let mut ram = Ram::with_words(0, &[]);
    let start = snapshot(&mut cpu);
    let x = 0x8123_4567u32;
    let y = 0x5176_0011u32;
    for high in 0..32 {
        for low in 0..64 {
            let imm = (high << 11) | low;
            ram.put_words(
                0,
                &[
                    0x0022_1826,       // xor r3,r1,r2
                    0x247f_0000 | imm, // addiu r31,r3,imm
                    0x3464_0000 | imm, // ori r4,r3,imm
                    0x3c05_0000 | imm, // lui r5,imm
                ],
            );
            cpu.state(&mut Stream::Read(&start)).unwrap();
            cpu.set_reg(1, x);
            cpu.set_reg(2, y);
            assert_eq!(cpu.run_plain(&mut ram, 4), 4);
            let mut expected = [0; 32];
            expected[1] = x;
            expected[2] = y;
            expected[3] = x ^ y;
            expected[31] = (x ^ y).wrapping_add_signed(imm as i16 as i32);
            expected[4] = (x ^ y) | imm;
            expected[5] = imm << 16;
            for (r, value) in expected.into_iter().enumerate() {
                assert_eq!(cpu.reg(r as u8), value, "r{r} with immediate {imm:#06x}");
            }
            assert_eq!(cpu.pc(), 16);
        }
    }
}

#[test]
fn direct_special_writes_use_the_old_operand_and_cancel_a_matching_load() {
    // The scalar and burst decoders share this ALU. Check against expected
    // register values, including all shift amounts and a wrapping ADDU.
    let mut cpu = Cpu::new(0);
    let start = snapshot(&mut cpu);
    let mut ram = Ram::with_words(0, &[]);
    let old = 0x8123_4567u32;
    let addend = 0xfedc_ba98u32;
    let loaded = 0x1234_5678;
    ram.put_words(0x100, &[loaded]);
    for shift in 0..32 {
        for (operation, result) in [
            (shift << 6, old << shift),
            ((shift << 6) | 2, old >> shift),
            ((shift << 6) | 3, ((old as i32) >> shift) as u32),
            (
                (1 << 21) | 0x21,
                (u64::from(old) + u64::from(addend)) as u32,
            ),
        ] {
            for rd in 0..32 {
                let word = operation | (2 << 16) | (rd << 11);
                ram.put_words(0, &[0x8c02_0100, word, 0]); // lw r2, op, nop
                cpu.state(&mut Stream::Read(&start)).unwrap();
                cpu.set_reg(1, addend);
                cpu.set_reg(2, old);
                assert_eq!(cpu.run_plain(&mut ram, 3), 3);
                let mut expected = [0; 32];
                expected[1] = addend;
                expected[2] = loaded;
                if rd != 0 {
                    expected[rd as usize] = result;
                }
                for (r, value) in expected.into_iter().enumerate() {
                    assert_eq!(cpu.reg(r as u8), value, "r{r}, word {word:#010x}");
                }
                assert_eq!(cpu.pc(), 12);
            }
        }
    }
}

#[test]
fn counted_signed_branches_and_register_steps_stop_at_signed_wrap_and_zero() {
    for (branch, initial, operation) in [
        (0x04e0_0004, 0x7fff_fff0, 0x00e4_3821),
        (0x04e1_0004, 0x8000_0010, 0x00e4_3823),
        (0x18e0_0004, 16, 0x00e4_3823),
        (0x1ce0_0004, 0xffff_fff0, 0x00e4_3821),
    ] {
        let program = [
            0x8c27_0000,
            0,
            0x3484_0001,
            0x3084_0001,
            0x3884_0000,
            0x0004_2000,
            operation,
            0xac27_0000,
            branch,
            0,
            0x2407_0000,
            0x1000_fff4,
            0,
            0x1000_ffff,
            0,
        ];
        let machine = || {
            let mut ram = Ram::with_words(0, &program);
            ram.put_words(256, &[initial]);
            let mut cpu = Cpu::new(0);
            cpu.set_reg(1, 256);
            cpu.set_reg(4, 1);
            (cpu, ram)
        };
        for ticks in 185..244 {
            let (mut batch, mut mem) = machine();
            let (mut scalar, mut reference) = machine();
            assert_eq!(batch.run_plain(&mut mem, ticks), ticks);
            for _ in 0..ticks {
                assert_eq!(scalar.step(&mut reference), Step::Retired);
            }
            assert_eq!(snapshot(&mut batch), snapshot(&mut scalar));
            assert_eq!(mem.bytes, reference.bytes);
        }
    }
}

#[test]
fn idle_jump_matches_interrupts_pending_loads_and_code_changes() {
    const J: u32 = 0x0800_0002; // J 8
    for slot in [0, 1] {
        for budget in [0, 1, 2, 3, 4, 7, 8, 31, 64, 127, 128, 257] {
            let start = || {
                let mut ram = Ram::with_words(0, &[0x4081_6000, 0x8c02_0100, J, 0]);
                ram.put_words(0x100, &[0xdead_beef]);
                let mut cpu = Cpu::new(0);
                cpu.set_reg(1, 0x401);
                for _ in 0..2 + slot {
                    assert_eq!(cpu.step(&mut ram), Step::Retired);
                }
                (cpu, ram)
            };
            let (mut batch, mut mem) = start();
            let (mut reference, mut ram) = start();
            let (mut plain, mut bus) = start();
            assert!(batch.idle_jump(&mem));
            assert_eq!(plain.run_plain(&mut bus, budget), budget);
            assert_eq!(batch.run_iop(&mut mem, budget), budget);
            for _ in 0..budget {
                assert_eq!(reference.step(&mut ram), Step::Retired);
            }
            assert_eq!(snapshot(&mut batch), snapshot(&mut reference));
            assert_eq!(snapshot(&mut plain), snapshot(&mut reference));
            batch.set_external_irq(true);
            plain.set_external_irq(true);
            reference.set_external_irq(true);
            assert!(!batch.idle_jump(&mem));
            assert_eq!(plain.run_plain(&mut bus, 8), 0);
            assert_eq!(plain.step(&mut bus), Step::Exception(0));
            assert_eq!(batch.run_iop(&mut mem, 8), 0);
            assert_eq!(batch.step(&mut mem), Step::Exception(0));
            assert_eq!(reference.step(&mut ram), Step::Exception(0));
            assert_eq!(snapshot(&mut batch), snapshot(&mut reference));
            assert_eq!(snapshot(&mut plain), snapshot(&mut reference));
        }
    }
    let mut cpu = Cpu::new(8);
    let mut mem = Ram::with_words(8, &[J, 0]);
    assert_eq!(cpu.run_plain(&mut mem, 31), 31);
    assert_eq!(mem.fetches.get(), 2);
    mem.put_words(8, &[0x2442_0001]);
    assert!(!cpu.idle_jump(&mem));
    assert_eq!(cpu.run_plain(&mut mem, 2), 2);
    assert_eq!(cpu.reg(2), 1);
    mem.put_words(8, &[J, 0x2442_0001]);
    let mut cpu = Cpu::new(8);
    assert!(!cpu.idle_jump(&mem));
    assert_eq!(cpu.run_plain(&mut mem, 8), 8);
    assert_eq!(cpu.reg(2), 4);
}

#[test]
fn a_single_tick_preserves_scalar_exits_and_pending_loads() {
    for word in [
        0,
        0x0800_0001,
        0x2442_0001,
        0x8822_0003,
        0x9822_0001,
        0xac22_0004,
        0x8c22_0002,
        0x8c22_1000,
        0x4002_6000,
        0x4802_0000,
        0xc822_0000,
        0x0000_000d,
    ] {
        let start = || {
            let mut ram = Ram::with_words(0, &[0x8c22_0000, word]);
            ram.put_words(0x100, &[0xdead_beef]);
            let mut cpu = Cpu::new(0);
            cpu.set_reg(1, 0x100);
            assert_eq!(cpu.step(&mut ram), Step::Retired);
            ram.fetches.set(0);
            (cpu, ram)
        };
        let (mut cpu, mut ram) = start();
        let (mut reference, mut mem) = start();
        let ticks = reference.run_plain_until_scalar(&mut mem, 1).0;
        assert_eq!(cpu.run_plain(&mut ram, 1), ticks, "{word:#x}");
        assert_eq!(ram.fetches.get(), 1);
        assert_eq!(snapshot(&mut cpu), snapshot(&mut reference), "{word:#x}");
        assert_eq!(ram.bytes, mem.bytes);
    }
}

#[test]
fn iop_wait_requires_live_ram_and_an_unchanged_pipeline() {
    let machine = || {
        let mut ram = Ram::with_words(0, &[0x8c020100, 0, 0x30420001, 0x1040fffc, 0x34030035]);
        let mut cpu = Cpu::new(0);
        assert_eq!(cpu.run_plain(&mut ram, 9), 9);
        (cpu, ram)
    };
    for budget in 1..=65 {
        let (mut fast, mut ram) = machine();
        let (mut slow, mut reference) = machine();
        let before = snapshot(&mut fast);
        assert_eq!(fast.iop_wait_period(&ram), Some(5));
        assert_eq!(snapshot(&mut fast), before);
        assert_eq!(fast.run_iop(&mut ram, budget), budget);
        for _ in 0..budget {
            assert_eq!(slow.step(&mut reference), Step::Retired);
        }
        assert_eq!(snapshot(&mut fast), snapshot(&mut slow));
    }
    let (cpu, mut ram) = machine();
    for (offset, word) in [
        (256, 1),
        (16, 0x24630001),
        (16, 0xac030100),
        (0, 0x8c021000),
    ] {
        let original = u32::from_le_bytes(ram.bytes[offset..offset + 4].try_into().unwrap());
        ram.put_words(offset, &[word]);
        assert_eq!(cpu.iop_wait_period(&ram), None);
        ram.put_words(offset, &[original]);
    }
}
