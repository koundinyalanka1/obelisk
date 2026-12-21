use super::*;

struct Ram([u8; 1024]);
impl EeBus for Ram {
    // Keep the polling fixtures at 256 scalar. Only the upper half
    // accepts local load/store bursts.
    fn local_ram(&self, a: u32, n: usize) -> bool {
        (512..=1024 - n).contains(&(a as usize))
    }
    fn load(&mut self, a: u32, n: usize) -> Option<u128> {
        let mut bytes = [0; 16];
        bytes[..n].copy_from_slice(self.0.get(a as usize..)?.get(..n)?);
        Some(u128::from_le_bytes(bytes))
    }
    fn store(&mut self, a: u32, n: usize, v: u128) -> bool {
        let Some(buf) = self.0.get_mut(a as usize..).and_then(|b| b.get_mut(..n)) else {
            return false;
        };
        buf.copy_from_slice(&v.to_le_bytes()[..n]);
        true
    }
    fn plain(&self, a: u32) -> Option<u32> {
        Some(u32::from_le_bytes(
            *self.0.get(a as usize..)?.first_chunk()?,
        ))
    }
}
fn program(code: &[u32]) -> Ram {
    let mut ram = Ram([0; 1024]);
    for (dst, w) in ram.0.as_chunks_mut::<4>().0.iter_mut().zip(code) {
        dst.copy_from_slice(&w.to_le_bytes())
    }
    ram
}

#[test]
fn performance_counter_selects_are_independent_and_clock_plain_bursts() {
    use emu_common::state::{State, Stream};
    let mut cpu = Cpu::new(0);
    let mut bus = program(&[
        0x4081c801, 0x4082c803, 0x4083c800, 0, 0, 0, 0x4004c801, 0x4005c803, 0x4006c800,
    ]);
    cpu.write(1, 10);
    cpu.write(2, 50);
    cpu.write(3, 0x80000000 | 0x24 | (0x30 << 10));
    for _ in 0..3 {
        assert_eq!(cpu.step(&mut bus), Step::Retired);
    }
    let mut scalar = cpu.clone();
    assert_eq!(cpu.run_plain_until_scalar(&mut bus, 40), 3);
    for _ in 0..3 {
        scalar.step(&mut bus);
    }
    assert!(scalar == cpu);
    let mut bytes = [0; 4096];
    cpu.state(&mut Stream::Write(&mut bytes)).unwrap();
    let mut restored = Cpu::new(0);
    restored.state(&mut Stream::Read(&bytes)).unwrap();
    assert!(restored == cpu);
    restored.cop0.regs[12] = 16;
    restored.cop0.tick(7);
    for _ in 0..3 {
        restored.step(&mut bus);
    }
    assert_eq!(restored.gpr[4], 14);
    assert_eq!(restored.gpr[5], 58);
    assert_eq!(restored.gpr[6] as u32, cpu.gpr[3] as u32);
}

#[test]
fn performance_cycles_respect_exception_mode_and_counter_enable() {
    let mut cp = Cpu::new(0).cop0;
    cp.regs[25] = 0x8000_0000 | 0x22 | (0x28 << 10);
    for status in [0, 8, 16, 2, 6] {
        cp.regs[12] = status;
        cp.tick(status + 1);
    }
    assert_eq!(cp.pcr, [3, 9]);
    cp.regs[12] = 2;
    cp.regs[25] &= 0x7fff_ffff;
    cp.tick(512);
    assert_eq!(cp.pcr, [3, 9]);
}

#[test]
fn local_loads_and_stores_match_steps_at_every_deadline() {
    let ops = [
        26, 27, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46, 49, 55, 57, 63,
    ];
    for op in ops {
        let offsets: &[u32] = match op {
            26 | 27 | 44 | 45 => &[0, 1, 2, 3, 4, 5, 6, 7],
            34 | 38 | 42 | 46 => &[0, 1, 2, 3],
            _ => &[0, 16, 32],
        };
        for &offset in offsets {
            let access = (op << 26) | (1 << 21) | (2 << 16) | offset;
            // Execute in a taken branch's delay slot and then load $zero.
            let mut ram = program(&[0x10000002, access, 0, 0x78200007, 0x24430001]);
            let mut cpu = Cpu::new(0);
            cpu.write(1, 512);
            cpu.gpr[2] = 0x12345678_90abcdef_fedcba98_76543210;
            cpu.fpr[2] = 0x7f000000;
            for (i, byte) in ram.0[512..560].iter_mut().enumerate() {
                *byte = 0xab + i as u8;
            }
            for budget in 0..=4 {
                let mut fast = cpu.clone();
                let mut scalar = cpu.clone();
                let mut expected = Ram(ram.0);
                let mut actual = Ram(ram.0);
                for _ in 0..budget {
                    assert_eq!(scalar.step(&mut expected), Step::Retired);
                }
                assert_eq!(fast.run_plain_until_scalar(&mut actual, budget), budget);
                assert!(fast == scalar, "op {op}, budget {budget}");
                assert_eq!(actual.0, expected.0);
            }
        }
    }
}

#[test]
fn burst_defers_shared_accesses_and_faults_without_touching_the_delay_slot() {
    for (w, base, code) in [
        (0xac220000, 256, None),    // Nonlocal store
        (0x8c220000, 256, None),    // Nonlocal load
        (0x88220003, 256, None),    // Nonlocal LWL
        (0xb4220005, 256, None),    // Nonlocal SDR
        (0xac220001, 512, Some(5)), // Misaligned local store
        (0x8c220002, 512, Some(4)), // Misaligned local load
    ] {
        let mut ram = program(&[0x10000002, w, 0, 0]);
        let mut cpu = Cpu::new(0);
        cpu.write(1, base);
        cpu.write(2, 0xfeed);
        let before = ram.0;
        let mut expected = cpu.clone();
        assert_eq!(expected.step(&mut ram), Step::Retired);
        assert_eq!(cpu.run_plain_until_scalar(&mut ram, 9), 1);
        assert!(cpu == expected);
        assert_eq!(ram.0, before);
        assert_eq!(
            cpu.step(&mut ram),
            code.map_or(Step::Retired, Step::Exception)
        );
        if code.is_some() {
            assert_eq!(cpu.cop0.regs[14], 0);
            assert_ne!(cpu.cop0.regs[13] >> 31, 0);
        }
    }
}

#[test]
fn local_burst_checks_tlb_write_permission_and_count_before_retiring() {
    let mut ram = program(&[0x8c220000, 0xac220004]);
    let mut cpu = Cpu::power_on();
    cpu.pc = 0x80000000;
    cpu.next_pc = cpu.pc + 4;
    cpu.write(1, 0x400200);
    cpu.cop0.regs[12] = 0x18001;
    cpu.cop0.regs[10] = 0x400003;
    cpu.cop0.regs[2] = 2; // Valid but clean
    cpu.cop0.control(2).unwrap();
    ram.store(512, 4, 77);
    assert_eq!(cpu.run_plain_until_scalar(&mut ram, 10), 1);
    assert_eq!(cpu.gpr[2], 77);
    assert_eq!(cpu.cop0.regs[8], 0);
    assert_eq!(cpu.step(&mut ram), Step::Exception(1));
    assert_eq!(cpu.cop0.regs[8], 0x400204);
    assert_eq!(ram.load(516, 4), Some(0));

    let mut cpu = Cpu::new(0);
    cpu.write(1, 512);
    cpu.cop0.regs[12] = 0x18001;
    cpu.cop0.regs[11] = 1;
    assert_eq!(cpu.run_plain_until_scalar(&mut ram, 10), 1);
    assert_eq!(cpu.step(&mut ram), Step::Exception(0));
    assert_eq!(cpu.cop0.regs[14], 4);
    assert_eq!(ram.load(516, 4), Some(0));
}

#[test]
fn cached_translations_follow_asids_permissions_tlb_replacement_and_state_load() {
    use emu_common::state::{State, Stream};
    let mut cpu = Cpu::power_on();
    let cp = &mut cpu.cop0;
    cp.regs[12] = 0;
    cp.regs[10] = 0x400003;
    cp.regs[2] = (5 << 6) | 2;
    cp.control(2).unwrap();
    assert_eq!(cp.cached(0x400018, false), Ok(0x5018));
    assert_eq!(cp.cached(0x400abc, false), Ok(0x5abc));
    assert_eq!(cp.cached(0x400abc, true), Err(1));
    cp.regs[10] += 1;
    assert_eq!(cp.cached(0x400018, false), Err(2));
    cp.regs[10] -= 1;
    let mut bytes = [0; 2048];
    cp.state(&mut Stream::Write(&mut bytes)).unwrap();
    cp.regs[2] = (12 << 6) | 6;
    cp.control(2).unwrap();
    assert_eq!(cp.cached(0x400abc, false), Ok(0xcabc));
    assert_eq!(cp.cached(0x400018, true), Ok(0xc018));
    cp.state(&mut Stream::Read(&bytes)).unwrap();
    assert_eq!(cp.cached(0x400abc, false), Ok(0x5abc));
    assert_eq!(cp.cached(0x400018, true), Err(1));
    cp.regs[12] = 4;
    assert_eq!(cp.cached(0x400018, true), Ok(0x400018));
}

#[test]
fn floating_and_packed_bursts_match_scalar_steps_and_defer_reserved_slots() {
    let mut ram = program(&[
        0x44810800, 0x44821000, 0x460208c0, 0x46030902, 0x70222820, 0x70220008, 0x10000002,
        0x4600003f,
    ]);
    let mut cpu = Cpu::new(0);
    cpu.write(1, 1.25f32.to_bits() as u64);
    cpu.write(2, 2.75f32.to_bits() as u64);
    let mut fast = cpu.clone();
    for _ in 0..7 {
        assert_eq!(cpu.step(&mut ram), Step::Retired);
        assert_eq!(fast.run_plain_until_scalar(&mut ram, 1), 1);
        assert!(fast == cpu);
    }
    assert_eq!(fast.run_plain_until_scalar(&mut ram, 3), 0);
    assert!(fast == cpu);
    assert_eq!(fast.step(&mut ram), Step::Exception(10));
    assert_eq!(fast.cop0.regs[14], 24);
}

#[test]
fn burst_matches_steps_at_every_loop_boundary() {
    let mut ram = program(&[0x24010025, 0x2421ffff, 0x1420fffe, 0, 0x1000ffff, 0]);
    let mut scalar = Cpu::new(0);
    for cycles in 0..=300 {
        let mut fast = Cpu::new(0);
        assert_eq!(fast.run_plain_until_scalar(&mut ram, cycles), cycles);
        assert!(fast == scalar, "deadline {cycles}");
        assert_eq!(scalar.step(&mut ram), Step::Retired);
    }
    let mut fast = Cpu::new(16);
    fast.cop0.regs[12] = 0x18001;
    fast.cop0.regs[11] = 77;
    assert_eq!(fast.run_plain_until_scalar(&mut ram, 500), 77);
    assert_eq!(fast.step(&mut ram), Step::Exception(0));
    assert_eq!(fast.cop0.regs[14], 16);
}

#[test]
fn random_plain_traces_preserve_all_registers() {
    let mut seed = 7u32;
    for _ in 0..64 {
        let words: [u32; 128] = core::array::from_fn(|_| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let op = [9, 10, 11, 12, 13, 14, 15, 25][(seed >> 29) as usize];
            (op << 26) | seed & 0x3ffffff
        });
        let mut ram = program(&words);
        let mut cpu = Cpu::new(0);
        cpu.gpr[1..].fill(u128::MAX);
        let mut fast = cpu.clone();
        for _ in words {
            assert_eq!(cpu.step(&mut ram), Step::Retired);
        }
        assert_eq!(fast.run_plain_until_scalar(&mut ram, 128), 128);
        assert!(fast == cpu);
    }
}

#[test]
fn delay_slot_fault_left_for_scheduler() {
    let mut ram = program(&[0x10000002, 0x20210001]);
    let mut cpu = Cpu::new(0);
    cpu.write(1, i32::MAX as u64);
    assert_eq!(cpu.run_plain_until_scalar(&mut ram, 10), 1);
    assert_eq!(cpu.pc, 4);
    assert_eq!(cpu.step(&mut ram), Step::Exception(12));
    assert_eq!(cpu.cop0.regs[14], 0);
    assert_eq!(cpu.cop0.regs[13], 0x80000030);
    assert_eq!(cpu.pc, 0x80000180);
}

#[test]
fn quadword_scalar_writes_and_both_multiply_units() {
    let mut ram = program(&[
        0x78010100, 0x2401fffd, 0x7c010110, 0x24020007, 0x00221818, 0x70222018, 0x70222820,
        0x7022001a,
    ]);
    let mut cpu = Cpu::new(0);
    let high = 0x123456789abcdef0u128 << 64;
    ram.store(256, 16, high | 1);
    for _ in 0..7 {
        assert_eq!(cpu.step(&mut ram), Step::Retired);
    }
    assert_eq!(ram.load(272, 16), Some(high | (-3i64 as u64 as u128)));
    assert_eq!((cpu.lo as i64, cpu.lo1 as i64), (-21, -42));
    assert_eq!(
        (cpu.gpr[3] as i64, cpu.gpr[4] as i64, cpu.gpr[5] as i64),
        (-21, -21, -42)
    );
    assert_eq!(cpu.step(&mut ram), Step::Retired);
    assert_eq!((cpu.lo1, cpu.hi1 as i64), (0, -3));
}

#[test]
fn even_odd_tlb_pages_asids_scratch_and_interrupt_gate() {
    let mut cpu = Cpu::power_on();
    let cp = &mut cpu.cop0;
    cp.regs[12] = 0x401;
    cp.regs[13] = 0x400;
    assert!(!cp.pending());
    cp.control(56).unwrap();
    assert!(cp.pending());
    cp.control(57).unwrap();
    assert!(!cp.pending());
    cp.regs[0] = 47;
    cp.regs[10] = 0x400007;
    cp.regs[2] = (5 << 6) | 6;
    cp.regs[3] = (9 << 6) | 2;
    cp.control(2).unwrap();
    assert_eq!(cp.translate(0x400321, true), Ok(0x5321));
    assert_eq!(cp.translate(0x401abc, false), Ok(0x9abc));
    assert_eq!(cp.translate(0x401abc, true), Err(1));
    cp.regs[10] = 0x400008;
    assert_eq!(cp.translate(0x400000, false), Err(2));
    cp.regs[2] = 0x80000007;
    cp.regs[5] = 0; // The scratch mapping spans all 16 KiB even with a zero mask.
    cp.control(2).unwrap();
    assert_eq!(cp.translate(0x403ffc, true), Ok(0x70003ffc));
    assert_eq!(cp.translate(0x404000, false), Err(2));
}

#[test]
fn extended_exponent_and_signed_flush() {
    use float::{pack, unpack};
    assert_eq!(pack(unpack(0x807fffff)), 0x80000000);
    for v in [0x00800000, 0x3f800000, 0x7f800000, 0xffffffff] {
        assert_eq!(pack(unpack(v)), v)
    }
    assert!(unpack(0x7fffffff).is_finite());
    assert_eq!(pack(unpack(0x7fffffff) * 2.), 0x7fffffff);
    assert_eq!(pack(unpack(0xffffffff) * 2.), 0xffffffff);
}

#[test]
fn macro_micro_add_and_end_delay_xgkick() {
    let mut vu = Vu0::default();
    vu.vf[1] = [1f32.to_bits(); 4];
    vu.vf[2] = [2f32.to_bits(); 4];
    let add = 0x01e208e8;
    vu.macro_op(add).unwrap();
    let expected = vu.vf[3];
    assert_eq!(expected, [3f32.to_bits(); 4]);
    vu.vf[3] = [0; 4];
    vu.vi[1] = 19;
    vu.code[..16]
        .copy_from_slice(&program(&[0x80000efc, add | 1 << 30, 0x8000033c, 0x2ff]).0[..16]);
    vu.start(0);
    assert_eq!(vu.step_scalar(), Ok(Some(19)));
    assert_eq!(vu.vf[3], expected);
    assert!(vu.running);
    assert_eq!(vu.step_scalar(), Ok(None));
    assert!(!vu.running);
}

#[test]
fn polling_observes_new_samples_and_preserves_deadlines() {
    for (code, value, period) in [
        (&[0x8c220004, 0x1440fffe, 0][..], 0x80000000, 3),
        (&[0x8c220004, 0x30420100, 0x1040fffd, 0][..], 0x80000000, 4),
        (&[0x8c220004, 0x30420100, 0x1440fffd, 0][..], 0x8100, 4),
        (
            &[0x8c220004, 0x30420100, 0, 0, 0, 0x1040fffa, 0x24020100][..],
            0,
            7,
        ),
        (
            &[0x8c220004, 0x30420100, 0, 0x1440fffc, 0x2402fffe][..],
            0x100,
            5,
        ),
    ] {
        let mut ram = program(code);
        ram.store(260, 4, value);
        let mut cpu = Cpu::new(0);
        cpu.write(1, 256);
        cpu.gpr[2] = u128::MAX;
        for cycles in 0..=150 {
            let mut expected = cpu.clone();
            let mut actual = cpu.clone();
            let ran = actual.run_plain_until_scalar(&mut ram, cycles);
            assert_eq!(ran, cycles / period * period);
            for _ in 0..ran {
                expected.step(&mut ram);
            }
            assert!(actual == expected);
        }
        ram.store(260, 4, if period == 3 { 0 } else { value ^ 256 });
        assert_eq!(cpu.run_plain_until_scalar(&mut ram, 500), 0);
        assert_eq!(cpu.gpr[2], u128::MAX);
    }
}

#[test]
fn polling_with_repeated_address_setup_is_stable_at_every_deadline() {
    // ORI r1,r3,256 / LW r2,0(r1) / ANDI r2,r2,4 / BEQZ r2,-4 / NOP
    let mut ram = program(&[0x34610100, 0x8c220000, 0x30420004, 0x1040fffc, 0]);
    let mut initial = Cpu::new(4);
    initial.write(1, 256);
    initial.gpr[2] = u128::MAX;
    for budget in 0..=100 {
        let mut actual = initial.clone();
        let mut expected = initial.clone();
        let ran = actual.run_plain_until_scalar(&mut ram, budget);
        assert_eq!(ran, budget / 5 * 5);
        for _ in 0..ran {
            assert_eq!(expected.step(&mut ram), Step::Retired);
        }
        assert!(actual == expected);
    }
    for setup in [0x34610104, 0x34410100, 0x34630100, 0x24610100] {
        ram.store(0, 4, setup);
        let mut cpu = initial.clone();
        cpu.write(2, 0);
        assert_eq!(cpu.run_plain_until_scalar(&mut ram, 100), 0);
    }
}

#[test]
fn polling_rejects_mutating_bases_unaligned_reads_and_delay_effects() {
    for code in [
        [0x8c420000, 0x1040fffe, 0],
        [0x8c220001, 0x1040fffe, 0],
        [0x8c220000, 0x1040fffe, 0x24630001],
        [0x8c220000, 0x1040ffff, 0],
    ] {
        let mut ram = program(&code);
        let mut cpu = Cpu::new(0);
        cpu.write(1, 256);
        cpu.write(2, 256);
        assert_eq!(cpu.run_plain_until_scalar(&mut ram, 40), 0);
    }
}

#[test]
fn padded_idle_branch_respects_delay_slot_and_deadline() {
    for slot in [0, 0x24210001] {
        let mut ram = program(&[0, 0, 0, 0, 0, 0, 0x1000fff9, slot]);
        let mut scalar = Cpu::new(0);
        for cycles in 0..=128 {
            let mut fast = Cpu::new(0);
            assert_eq!(fast.run_plain_until_scalar(&mut ram, cycles), cycles);
            assert!(fast == scalar, "deadline {cycles}, slot {slot:x}");
            assert_eq!(scalar.step(&mut ram), Step::Retired);
        }
    }
    // A branch at the first instruction cannot inspect the previous page.
    let mut ram = program(&[0x1000fffe, 0]);
    let mut cpu = Cpu::new(0);
    assert_eq!(cpu.run_plain_until_scalar(&mut ram, 32), 2);
    assert_eq!(cpu.pc, 0xffff_fffc);
}

#[test]
fn plain_fetch_retranslates_on_page_and_burst_boundaries() {
    let mut cpu = Cpu::power_on();
    cpu.pc = 0xffc;
    cpu.next_pc = 0x1000;
    cpu.cop0.regs[12] = 0;
    cpu.cop0.regs[2] = 2;
    cpu.cop0.regs[3] = (2 << 6) | 2;
    cpu.cop0.control(2).unwrap();
    struct Pages;
    impl EeBus for Pages {
        fn plain(&self, a: u32) -> Option<u32> {
            match a {
                0xffc => Some(0),
                0x2000 => Some(0x24010042),
                4 => Some(0x24010020),
                _ => None,
            }
        }
        fn load(&mut self, _: u32, _: usize) -> Option<u128> {
            unreachable!()
        }
        fn store(&mut self, _: u32, _: usize, _: u128) -> bool {
            unreachable!()
        }
    }
    assert_eq!(cpu.run_plain_until_scalar(&mut Pages, 2), 2);
    assert_eq!(cpu.gpr[1], 0x42);
    cpu.cop0.regs[3] = 2;
    cpu.cop0.control(2).unwrap();
    assert_eq!(cpu.run_plain_until_scalar(&mut Pages, 1), 1);
    assert_eq!(cpu.gpr[1], 0x20);
}

#[test]
fn cmsar0_selects_a_micro_entry_without_starting_execution() {
    let mut vu = Vu0::default();
    vu.pc = 19;
    vu.set_control(27, 0x10008);
    assert_eq!(vu.control(27), 8);
    assert_eq!(vu.control(26), 19);
    assert_eq!(vu.step_scalar(), Ok(None));
    assert!(!vu.running);
    vu.macro_op(0x39).unwrap();
    assert!(vu.running);
    assert_eq!(vu.pc, 8);
    vu.set_control(27, 4);
    assert_eq!(vu.pc, 8);
    vu.macro_op(0x38 | 6 << 6).unwrap();
    assert_eq!(vu.pc, 6);
    vu.macro_op(0x39).unwrap();
    assert_eq!(vu.pc, 4);
}

#[test]
fn micro_flag_checks_observe_four_cycles_and_survive_a_state_round_trip() {
    use emu_common::state::{State, Stream};
    let mut vu = Vu0::default();
    vu.status = 2;
    vu.mac = 0x80;
    vu.vi[7] = 0xffff;
    let nop = 0x2ff;
    let code = program(&[
        0x2a20_0040,
        0x01e0_0068, // FSSET 0x840 paired with ADD of VF00 to itself
        0x2c21_07ff,
        0x01e1_013c, // FSAND VI1, 0xfff paired with FTOI0
        0x3402_3800,
        nop, // FMAND VI2, VI7
        0x2c23_07ff,
        nop, // FSAND VI3, 0xfff
        0x2824_0042,
        nop, // FSEQ VI4, 0x842
        0x3405_3800,
        nop, // FMAND VI5, VI7
        0x2e06_0001,
        nop, // FSOR VI6, 1
    ]);
    vu.code[..56].copy_from_slice(&code.0[..56]);
    vu.start(0);
    vu.step_scalar().unwrap();
    assert_eq!(vu.status, 0x842);
    assert_eq!(vu.mac, 14);
    vu.step_scalar().unwrap();
    assert_eq!(vu.mac, 14);
    let mut bytes = [0; 10000];
    vu.state(&mut Stream::Write(&mut bytes)).unwrap();
    let mut loaded = Vu0::default();
    loaded.state(&mut Stream::Read(&bytes)).unwrap();
    for v in [&mut vu, &mut loaded] {
        for _ in 0..5 {
            v.step_scalar().unwrap();
        }
        assert_eq!(v.vi[1..7], [2, 0x80, 2, 1, 14, 0x843]);
    }
}

#[test]
fn vector_hazards_stall_both_halves_only_for_pending_components() {
    use emu_common::state::{State, Stream};
    let mut vu = Vu0::default();
    vu.vf[1] = [2f32.to_bits(); 4];
    vu.vf[3][1] = 3f32.to_bits();
    let code = program(&[
        0x8000033c, 0x010108e8, // ADD.x VF3,VF1,VF1
        0x8000033c, 0x00801928, // ADD.y VF4,VF3,VF0
        0x10010001, 0x01031968, // IADDIU VI1,VI0,1 and ADD.x VF5,VF3,VF3
        0x03002800, 0x000002ff, // SQ.x VF5,0(VI0)
    ]);
    vu.code[..32].copy_from_slice(&code.0[..32]);
    vu.start(0);
    vu.step_scalar().unwrap();
    vu.step_scalar().unwrap();
    assert_eq!(vu.vf[4][1], 3f32.to_bits());
    assert_eq!(vu.pc, 2);
    let mut bytes = [0; 10000];
    vu.state(&mut Stream::Write(&mut bytes)).unwrap();
    let mut loaded = Vu0::default();
    loaded.state(&mut Stream::Read(&bytes)).unwrap();
    for v in [&mut vu, &mut loaded] {
        for _ in 0..2 {
            v.step_scalar().unwrap();
            assert_eq!((v.pc, v.vi[1]), (2, 0));
        }
        v.step_scalar().unwrap();
        assert_eq!((v.pc, v.vi[1]), (3, 1));
        for _ in 0..3 {
            v.step_scalar().unwrap();
            assert_eq!((v.pc, v.quad(0)), (3, 0));
        }
        v.step_scalar().unwrap();
        assert_eq!(v.quad(0), 8f32.to_bits() as u128);
    }
}

#[test]
fn upper_write_cancels_paired_lower_result_even_if_the_value_does_not_change() {
    let mut vu = Vu0::default();
    vu.vf[2] = [1f32.to_bits(); 4];
    // ADD.x VF1,VF0,VF0 and MOVE.w VF1,VF2.
    vu.code[..8].copy_from_slice(&program(&[0x8021133c, 0x01000068]).0[..8]);
    vu.start(0);
    vu.step_scalar().unwrap();
    assert_eq!(vu.vf[1], [0; 4]);
}

struct VectorBus(Vu0, Ram, u32);
impl EeBus for VectorBus {
    fn load(&mut self, a: u32, n: usize) -> Option<u128> {
        self.1.load(a, n)
    }
    fn store(&mut self, a: u32, n: usize, v: u128) -> bool {
        self.1.store(a, n, v)
    }
    fn plain(&self, a: u32) -> Option<u32> {
        self.1.plain(a)
    }
    fn local_ram(&self, a: u32, n: usize) -> bool {
        self.1.local_ram(a, n)
    }
    fn merge_window(&self) -> u32 {
        self.2
    }
    fn vu0(&mut self) -> Option<&mut Vu0> {
        Some(&mut self.0)
    }
}

#[test]
fn local_vu0_bursts_match_scalar_at_each_instruction_boundary() {
    use emu_common::state::{State, Stream};
    let code = [
        0xd801_0200, // LQC2 vf1,512(zero)
        0x48a2_1001, // QMTC2.I r2,vf2
        0x4be2_08e8, // VADD.xyzw vf3,vf1,vf2
        0x4820_1800, // QMFC2 zero,vf3
        0x4823_1801, // QMFC2.I r3,vf3
        0x48c4_0800, // CTC2 r4,vi1
        0x4a01_0872, // VIADDI vi1,vi1,1
        0x4845_0801, // CFC2.I r5,vi1
        0x1000_0002, // BEQ zero,zero,end
        0xf803_0210, // SQC2 vf3,528(zero) in the delay slot
        0x2406_0001,
    ];
    let init = || {
        let mut cpu = Cpu::new(0);
        cpu.gpr[2] = 0x3f800000_40000000_40400000_40800000;
        cpu.gpr[4] = 7;
        let mut bus = VectorBus(Vu0::default(), program(&code), u32::MAX);
        assert!(bus.store(512, 16, cpu.gpr[2]));
        (cpu, bus)
    };
    for budget in 0..=10 {
        let (mut fast, mut bus) = init();
        let (mut slow, mut reference) = init();
        assert_eq!(fast.run_plain_until_scalar(&mut bus, budget), budget);
        for _ in 0..budget {
            assert_eq!(slow.step(&mut reference), Step::Retired);
        }
        assert!(fast == slow);
        assert_eq!(bus.1.0, reference.1.0);
        let (mut a, mut b) = ([0; 10000], [0; 10000]);
        bus.0.state(&mut Stream::Write(&mut a)).unwrap();
        reference.0.state(&mut Stream::Write(&mut b)).unwrap();
        assert!(a == b);
    }
}

#[test]
fn vu0_bursts_stop_before_launch_faults_shared_memory_and_iop_ticks() {
    for word in [
        0x4a00_0038, // VCALLMS
        0x4a00_0039, // VCALLMSR
        0x4a00_0036, // reserved
        0x4901_0000, // BC2T
        0xd801_0201, // misaligned LQC2
        0xf801_0100, // SQC2 outside local memory
    ] {
        let mut bus = VectorBus(Vu0::default(), program(&[word]), 8);
        let mut cpu = Cpu::new(0);
        let original = cpu.clone();
        assert_eq!(cpu.run_plain_until_scalar(&mut bus, 8), 0);
        assert!(cpu == original);
        assert!(!bus.0.running);
    }
    for (window, budget, expected) in [(1, 4, 1), (2, 4, 2), (3, 4, 2), (4, 4, 4)] {
        let mut bus = VectorBus(Vu0::default(), program(&[0, 0x48c4_0800, 0, 0]), window);
        let mut cpu = Cpu::new(0);
        cpu.gpr[4] = 7;
        assert_eq!(cpu.run_plain_until_scalar(&mut bus, budget), expected);
        assert_eq!(bus.0.vi[1], if expected > 1 { 7 } else { 0 });
    }
}

#[test]
fn vu0_interlocks_keep_the_branch_target_and_allow_noninterlocked_transfers() {
    for (word, waits, accepts_m) in [
        (0x4a01_0072, true, false), // VIADDI
        (0x4a00_0038, true, false), // VCALLMS
        (0x4821_0801, true, false), // QMFC2.I
        (0x4841_0801, true, false), // CFC2.I
        (0x48a1_0801, true, true),  // QMTC2.I
        (0x48c1_0801, true, true),  // CTC2.I
        (0x4821_0800, false, false),
        (0x4841_0800, false, false),
        (0x48a1_0800, false, false),
        (0x48c1_0800, false, false),
    ] {
        let mut cpu = Cpu::new(0);
        let mut bus = VectorBus(Vu0::default(), program(&[0x10000002, word, 0, 0]), 8);
        bus.0.code[..16].copy_from_slice(
            &program(&[
                0x8000033c, 0x600002ff, // M and E
                0x8000033c, 0x000002ff,
            ])
            .0[..16],
        );
        bus.0.start(0);
        assert_eq!(cpu.step(&mut bus), Step::Retired);
        assert_eq!(cpu.run_plain_until_scalar(&mut bus, 8), 0);
        if waits {
            assert_eq!(cpu.step(&mut bus), Step::Stalled);
            assert_eq!((cpu.pc, cpu.next_pc, cpu.delay), (4, 12, true));
            assert_eq!(cpu.cop0.regs[9], 2);
            bus.0.step_scalar().unwrap();
            if !accepts_m {
                assert_eq!(cpu.step(&mut bus), Step::Stalled);
                bus.0.step_scalar().unwrap();
                assert!(!bus.0.running);
            }
        }
        assert_eq!(cpu.step(&mut bus), Step::Retired);
        assert_eq!(cpu.pc, 12);
    }
}

#[test]
fn compound_wait_loop_stops_at_each_deadline_and_resamples_ram() {
    // A branch-likely can annul its delay slot. Two RAM flags and a
    // conditional move determine the path back to the head of the loop.
    let mut ram = program(&[
        0x8c22_0000, // LW r2,0(r1)
        0x8c23_0004, // LW r3,4(r1)
        0x5443_0003, // BNEL r2,r3,check
        0x2404_0001, // ADDIU r4,zero,1
        0x9024_0008, // LBU r4,8(r1)
        0x0004_200a, // MOVZ r4,zero,r4
        0x1480_fff9, // check: BNE r4,zero,head
        0x0080_282d, // DADDU r5,r4,zero
        0x0000_000d, // BREAK
    ]);
    for second in [0, 1] {
        ram.store(512, 4, 1);
        ram.store(516, 4, second);
        ram.store(520, 1, 1);
        let mut initial = Cpu::new(0);
        initial.write(1, 512);
        initial.gpr[4] = u128::MAX;
        for count in [0, u32::MAX - 100] {
            for status in [0, 0x18001] {
                initial.cop0.regs[9] = count;
                initial.cop0.regs[11] = count.wrapping_add(263);
                initial.cop0.regs[12] = status;
                let mut scalar = initial.clone();
                for budget in 0..=512 {
                    let mut fast = initial.clone();
                    let mut visits = 0;
                    let ran = fast.run_observed(&mut ram, budget, |_, _| visits += 1);
                    assert_eq!(ran, if status == 0 { budget } else { budget.min(263) });
                    assert!(fast == scalar, "deadline {budget} status {status:x}");
                    if budget == 512 {
                        assert!(
                            visits < 64,
                            "{visits} visits status={status:x} count={count} second={second}"
                        );
                    }
                    if !scalar.cop0.pending() {
                        assert_eq!(scalar.step(&mut ram), Step::Retired);
                    }
                }
            }
        }
        initial.cop0.regs[12] = 0;
        initial.run_plain_until_scalar(&mut ram, 513);
        ram.store(516, 4, 1);
        ram.store(520, 1, 0);
        assert!(initial.run_plain_until_scalar(&mut ram, 512) < 16);
        assert_eq!(initial.pc, 32);
        assert_eq!(initial.gpr[5], 0);
    }
}

#[test]
fn repeated_registers_do_not_hide_memory_or_coprocessor_updates() {
    for body in [
        // Increment a memory word and restore the temporary register.
        [0x8c22_0000, 0x2442_0001, 0xac22_0000, 0x2402_0000],
        // MTHI followed by MFHI and increment, with a changing HI at the branch.
        [0x0000_1010, 0x2442_0001, 0x0040_0011, 0x2402_0000],
        // ADD.S f0,f0,f1
        [0x4601_0000, 0, 0, 0],
    ] {
        let mut ram = program(&[body[0], body[1], body[2], body[3], 0x1420_fffb, 0]);
        let mut scalar_ram = Ram(ram.0);
        let mut cpu = Cpu::new(0);
        cpu.write(1, 512);
        cpu.fpr[1] = 1f32.to_bits();
        let mut scalar = cpu.clone();
        for _ in 0..600 {
            assert_eq!(scalar.step(&mut scalar_ram), Step::Retired);
        }
        assert_eq!(cpu.run_plain_until_scalar(&mut ram, 600), 600);
        assert!(cpu == scalar);
        assert_eq!(ram.0, scalar_ram.0);
    }
}

#[test]
fn register_streams_match_scalar_at_every_budget_and_base_writeback() {
    for op in [30, 31, 49, 57] {
        let step = if op <= 31 { 16 } else { 4 };
        let code: [u32; 32] =
            core::array::from_fn(|i| (op << 26) | (9 << 21) | (i as u32) << 16 | (i as u32 * step));
        let mut ram = program(&code);
        for (i, b) in ram.0[512..].iter_mut().enumerate() {
            *b = (i ^ 73) as u8;
        }
        // Loading r9 changes the effective address of the next LQ.
        ram.store(512 + 9 * 16, 16, 496);
        let mut initial = Cpu::new(0);
        initial.gpr[1..].fill(u128::MAX);
        initial.fpr.fill(0x80402010);
        initial.gpr[9] = if op <= 31 { 519 } else { 512 };
        let mut scalar = initial.clone();
        let mut expected = Ram(ram.0);
        for budget in 0..=32 {
            let mut fast = initial.clone();
            let mut actual = Ram(ram.0);
            let mut visits = 0;
            let ran = fast.run_observed(&mut actual, budget, |pc, word| {
                assert_eq!(pc, visits * 4);
                assert_eq!(word, code[visits as usize]);
                visits += 1;
            });
            assert_eq!((ran, visits), (budget, budget));
            assert!(fast == scalar, "op {op}, deadline {budget}");
            assert_eq!(actual.0, expected.0);
            assert_eq!(scalar.step(&mut expected), Step::Retired);
        }
    }
}

#[test]
fn register_stream_fetches_after_stores_and_defers_nonlocal_data() {
    let stores = [0x7c22_0000, 0x7c23_0010, 0x7c24_0020, 0x7c25_0030];
    let mut ram = program(&[]);
    for (i, word) in stores.iter().enumerate() {
        ram.store(512 + 4 * i as u32, 4, *word as u128);
    }
    let mut cpu = Cpu::new(512);
    cpu.write(1, 512);
    cpu.gpr[2] = 0x2405_0011 << 32;
    assert_eq!(cpu.run_plain_until_scalar(&mut ram, 4), 4);
    assert_eq!(cpu.gpr[5], 17);
    assert_eq!(ram.load(528, 16), Some(0));

    let mut ram = program(&stores);
    let mut cpu = Cpu::new(0);
    cpu.write(1, 992);
    cpu.gpr[2] = 7;
    cpu.gpr[3] = 9;
    assert_eq!(cpu.run_plain_until_scalar(&mut ram, 4), 2);
    assert_eq!(cpu.pc, 8);
    assert_eq!(ram.load(992, 16), Some(7));
    assert_eq!(ram.load(1008, 16), Some(9));
}

#[test]
fn mov_s_preserves_packed_fields_including_self_copies() {
    for value in [0x007f0017u32, 1, 0x80001234, 0x7fffffff, 0xffffffff] {
        for dst in [0, 7] {
            let mut ram = program(&[
                0xc4200000, // LWC1 f0,0(r1)
                0x46000006 | dst << 6,
                0xe4200004 | dst << 16,
            ]);
            let mut initial = Cpu::new(0);
            initial.write(1, 512);
            initial.fcsr |= 0xc000;
            ram.store(512, 4, u128::from(value));
            for burst in [false, true] {
                let mut cpu = initial.clone();
                ram.store(516, 4, 0);
                if burst {
                    assert_eq!(cpu.run_plain_until_scalar(&mut ram, 3), 3);
                } else {
                    for _ in 0..3 {
                        assert_eq!(cpu.step(&mut ram), Step::Retired);
                    }
                }
                assert_eq!(ram.load(516, 4), Some(u128::from(value)));
                assert_eq!(cpu.fcsr, initial.fcsr);
            }
        }
    }
}

#[test]
fn cached_vector_issue_matches_scalar_after_code_changes_and_collisions() {
    use emu_common::state::{State, Stream};
    let mut cache = crate::vu::AccessCache::default();
    let mut slow = Vu1::default();
    let mut fast = Vu1::default();
    let (mut a, mut b) = ([0; 35000], [0; 35000]);
    for (pc, upper, lower) in [
        (0, 0x010108e8, 0x8000033c),
        (0, 0x010108e8, 0x8000033c),
        (0, 0x008108e8, 0x8000033c),
        (0, 0x008108e8, 0x8021133c),
        (0, 0x000002ff, 0x01e103ff), // LQ at the last quadword
        (0, 0x000002ff, 0x03e00801), // SQ with upper NOP
        (0, 0x000002ff, 0x8000033c), // two NOPs
        (0, 0x800002ff, 0x8000033c), // immediate, not a lower NOP
        (0, 0x01e108e8, 0x01e203ff), // LQ with active upper
        (0, 0x01e108e8, 0x01e303ff), // both target VF3
        (0, 0x01e108e8, 0x81e1037c), // LQI
        (0, 0x01e108e8, 0x81e00bbf), // SQD
        (512, 0x010108e8, 0x8000033c),
        (0, 0, 0),
    ] {
        let at = pc as usize * 8;
        let code = program(&[lower, upper, 0x10010001, 0x41031968, 0x03002800, 0x000002ff]);
        for vu in [&mut slow, &mut fast] {
            vu.code[at..at + 24].copy_from_slice(&code.0[..24]);
            vu.vf[1] = [2f32.to_bits(); 4];
            vu.data[16368..].copy_from_slice(&0x709324095ab32u128.to_le_bytes());
            vu.start(pc);
        }
        for _ in 0..12 {
            assert_eq!(slow.step_scalar(), fast.step_cached(&mut cache));
            slow.state(&mut Stream::Write(&mut a)).unwrap();
            fast.state(&mut Stream::Write(&mut b)).unwrap();
            assert!(
                a == b,
                "different VU state at {pc} after {upper:x}/{lower:x}"
            );
        }
    }
}

#[test]
fn vu_lookahead_never_crosses_end_kicks_or_unverified_code() {
    let mut cache = crate::vu::AccessCache::default();
    let mut vu = Vu1::default();
    for (lo, hi) in [
        (0x800006fc, 0x2ff),      // XGKICK
        (0x8000033c, 0x400002ff), // E
        (0x8000033c, 0x1e00030),  // reserved upper
        (0xfe000000, 0x2ff),      // reserved lower
    ] {
        vu.code[..8].copy_from_slice(&program(&[lo, hi]).0[..8]);
        vu.start(0);
        let _ = vu.step_cached(&mut cache);
        assert_eq!(
            vu.local_cycles(&cache, 8),
            if hi == 0x400002ff { 0 } else { 8 }
        );
        vu.start(0);
        assert_eq!(vu.local_cycles(&cache, 8), 0);
    }
    // The same bit pattern in an immediate does not kick PATH1.
    vu.code[..8].copy_from_slice(&program(&[0x800006fc, 0x800002ff]).0[..8]);
    vu.start(0);
    assert_eq!(vu.step_cached(&mut cache), Ok(None));
    vu.start(0);
    assert_eq!(vu.local_cycles(&cache, 8), 8);
    vu.code[7] = 0;
    assert_eq!(vu.local_cycles(&cache, 8), 0);
}

#[test]
fn vu_lookahead_checks_both_delay_slots_and_latched_targets() {
    let mut cache = crate::vu::AccessCache::default();
    let mut vu = Vu1::default();
    // Branch to pair 5, bypassing a kick at pair 2. The next kick at
    // pair 7 must bound the grant after the branch has issued.
    let branch = program(&[0x40000004, 0x2ff]);
    let kick = program(&[0x800006fc, 0x2ff]);
    vu.code[..8].copy_from_slice(&branch.0[..8]);
    vu.code[16..24].copy_from_slice(&kick.0[..8]);
    vu.code[56..64].copy_from_slice(&kick.0[..8]);
    vu.start(0);
    assert_eq!(vu.step_cached(&mut cache), Ok(None));
    assert_eq!(vu.local_cycles(&cache, 0), 0);
    assert_eq!(vu.local_cycles(&cache, 8), 3);
    vu.start(0);
    assert_eq!(vu.local_cycles(&cache, 1), 1);
    assert_eq!(vu.local_cycles(&cache, 8), 4);
    vu.code[8..16].copy_from_slice(&kick.0[..8]);
    assert_eq!(vu.local_cycles(&cache, 8), 1);
    vu.step_cached(&mut cache).unwrap();
    assert_eq!(vu.local_cycles(&cache, 8), 0);
    assert_eq!(vu.step_cached(&mut cache), Ok(Some(0)));
    assert_eq!(vu.pc, 5);
    // A previously decoded branch in a delay slot cannot be treated
    // as a sequential instruction at its predecessor's destination.
    vu.code[8..16].copy_from_slice(&branch.0[..8]);
    vu.start(1);
    vu.step_cached(&mut cache).unwrap();
    vu.start(0);
    vu.step_cached(&mut cache).unwrap();
    assert_eq!(vu.local_cycles(&cache, 8), 1);
}

#[test]
fn vu1_lookahead_keeps_all_four_code_banks_and_checks_rewrites() {
    let mut vu = Vu1::default();
    let mut cache = crate::vu::PairCache::<2048>::default();
    for bank in 0..4 {
        let at = bank * 4096;
        let pair = program(&[0x10010001 + bank as u32, 0x2ff]);
        vu.code[at..at + 8].copy_from_slice(&pair.0[..8]);
        vu.start((at / 8) as u16);
        assert_eq!(vu.step_cached(&mut cache), Ok(None));
    }
    for bank in 0..4 {
        let at = bank * 4096;
        vu.start((at / 8) as u16);
        assert_eq!(vu.local_cycles(&cache, 1), 1);
        // VIF can replace a previously local pair with XGKICK.
        vu.code[at..at + 4].copy_from_slice(&0x800006fcu32.to_le_bytes());
        assert_eq!(vu.local_cycles(&cache, 1), 0);
        assert_eq!(vu.step_cached(&mut cache), Ok(Some(0)));
    }
}

#[test]
fn vu_lookahead_follows_live_branches_only_with_unchanged_operands() {
    const NOP: u32 = 0x8000033c;
    const KICK: u32 = 0x800006fc;
    const SET_I1: u32 = 0x10010001;
    const BNE: u32 = 0x29 << 25 | 2 << 16 | 1 << 11 | 3;
    const JALR: u32 = 0x25 << 25 | 1 << 16 | 1 << 11;
    let mut cache = crate::vu::AccessCache::default();
    // Pair 1 branches to 5. The first kick is at 3 or 7. A write to
    // either input before the branch ends the grant after its slot.
    for (first, branch, slot, i1, i2, grant, kick) in [
        (NOP, BNE, NOP, 1, 0, 5, 7),
        (NOP, BNE, NOP, 1, 1, 3, 3),
        (SET_I1, BNE, NOP, 0, 0, 3, 7),
        (0x10020001, BNE, NOP, 1, 0, 3, 3),
        (0x10030001, BNE, NOP, 1, 0, 5, 7),
        (NOP, BNE, SET_I1, 0, 1, 5, 7),
        (NOP, 0x2c << 25 | 1 << 11 | 3, NOP, 0xffff, 0, 5, 7),
        (NOP, JALR, NOP, 0x805, 0, 5, 7),
    ] {
        let mut vu = Vu1::default();
        for (i, lo) in [first, branch, slot, KICK, NOP, NOP, NOP, KICK]
            .into_iter()
            .enumerate()
        {
            vu.code[i * 8..i * 8 + 8].copy_from_slice(&program(&[lo, 0x2ff]).0[..8]);
            vu.start(i as u16);
            vu.step_cached(&mut cache).unwrap();
        }
        vu.start(0);
        vu.vi[1] = i1;
        vu.vi[2] = i2;
        for limit in 1..=8 {
            assert_eq!(vu.local_cycles(&cache, limit), limit.min(grant));
        }
        for _ in 0..if kick == 7 { 5 } else { 3 } {
            assert_eq!(vu.step_scalar(), Ok(None));
        }
        assert_eq!(vu.pc, kick);
        assert_eq!(vu.step_scalar(), Ok(Some(0)));
    }
}

#[test]
fn vu_lookahead_tracks_link_and_slot_writes_across_jumps() {
    let mut cache = crate::vu::AccessCache::default();
    let mut vu = Vu1::default();
    // BAL writes VI01 and its slot writes VI02. Neither old value
    // can supply the target of a JR at pair 4.
    for reg in [1, 2, 3] {
        for (pc, lo) in [
            (0, 0x42010003),
            (1, 0x10020007),
            (4, 0x48000000 | reg << 11),
        ] {
            let at = pc * 8;
            vu.code[at..at + 8].copy_from_slice(&program(&[lo, 0x2ff]).0[..8]);
            vu.start(pc as u16);
            vu.step_cached(&mut cache).unwrap();
        }
        vu.vi[1..4].fill(12);
        vu.start(0);
        assert_eq!(vu.local_cycles(&cache, 8), if reg == 3 { 8 } else { 4 });
        vu.step_scalar().unwrap();
        assert_eq!(vu.local_cycles(&cache, 8), if reg == 2 { 3 } else { 8 });
    }
}

#[test]
fn vector_bursts_stop_at_the_first_visible_event() {
    use emu_common::state::{State, Stream};
    let mut cache = crate::vu::AccessCache::default();
    for (lo, hi) in [
        (0x800006fc, 0x2ff),      // XGKICK
        (0x800006fc, 0x800002ff), // immediate with the same bits
        (0x8000033c, 0x400002ff), // E and its delay slot
        (0x8000033c, 0x1e00030),  // reserved upper
        (0xfe000000, 0x2ff),      // reserved lower
    ] {
        let code = program(&[
            0x8000033c, 0x010108e8, // VF3.x = VF1.x + VF1.x
            0x8000033c, 0x01031968, // wait for VF3.x
            0x40000002, 0x2ff, // branch past the first kick
            0x10010001, 0x2ff, // delay slot
            0x800006fc, 0x2ff, // unreachable XGKICK
            lo, hi, // branch target
            0x10020002, 0x2ff, // also the end delay slot when E is set
            0x8000033c, 0x400002ff, // E
            0x10030003, 0x2ff, // last integer write
        ]);
        for limit in 0..=16 {
            let mut slow = Vu1::default();
            let mut fast = Vu1::default();
            for vu in [&mut slow, &mut fast] {
                vu.code[..72].copy_from_slice(&code.0[..72]);
                vu.vf[1] = [2f32.to_bits(); 4];
                vu.start(0);
            }
            let mut event = Ok(None);
            let mut used = 0;
            while used < limit && slow.running && event == Ok(None) {
                event = slow.step_scalar();
                used += 1;
            }
            assert_eq!(fast.run_cached(&mut cache, limit), (used, event));
            let (mut a, mut b) = ([0; 35000], [0; 35000]);
            slow.state(&mut Stream::Write(&mut a)).unwrap();
            fast.state(&mut Stream::Write(&mut b)).unwrap();
            assert!(a == b, "different VU state at {limit} for {hi:x}/{lo:x}");
        }
    }
}

#[test]
fn decoded_specials_preserve_burst_boundaries_and_shift_amount() {
    // A needless scalar exit can move an IOP observation point even if
    // the result of the individual EE instruction is correct.
    for function in 0..64 {
        if !matches!(function, 0|2..=4|6..=11|15..=20|22..=27|33|35..=43|45|47|56|58..=60|62|63) {
            continue;
        }
        let word = 1 << 21 | 2 << 16 | 3 << 11 | 4 << 6 | function;
        let mut ram = program(&[word, 0]);
        let mut fast = Cpu::new(0);
        fast.write(1, 0xb4);
        fast.write(2, 0x8182_8384_8586_8788);
        fast.gpr[3] = 1 << 112;
        let mut slow = fast.clone();
        for _ in 0..2 {
            assert_eq!(slow.step(&mut ram), Step::Retired);
        }
        assert_eq!(
            fast.run_plain_until_scalar(&mut ram, 2),
            2,
            "SPECIAL {function:#x}"
        );
        assert!(fast == slow, "SPECIAL {function:#x}");
    }
}
