use super::issue::{PairCache, sets_mac};
use super::*;
use alloc::vec::Vec;

const NOP: u64 = 0x2ff_8000033c;
const END: u64 = 1 << 62;

pub(crate) struct Random(pub u32);
impl Random {
    pub(crate) fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0
    }
    pub(crate) fn below(&mut self, n: u32) -> u32 {
        ((u64::from(self.next()) * u64::from(n)) >> 32) as u32
    }
    pub(crate) fn one<T: Copy>(&mut self, of: &[T]) -> T {
        of[self.below(of.len() as u32) as usize]
    }
    /// Mostly ordinary numbers, with every edge of the format.
    pub(crate) fn number(&mut self) -> u32 {
        let v = self.next();
        match v >> 28 {
            0 => v & 0x807fffff,
            1 => v | 0x7f800000,
            2 => self.one(&[0, 1 << 31, 0x7fffffff, u32::MAX, 0x800000, 0x80800000]),
            3 => self.one(&[0x7f7fffff, 0x7f800000, 0xff800000, 0x3f800000, 0xbf800000]),
            4 => (v & 0x80ffffff) | 0x7e000000,
            5 => (v & 0x807fffff) | self.below(3) << 23,
            6 => self.below(65536) << 4,
            _ => (v & 0x807fffff) | (120 + self.below(16)) << 23,
        }
    }
}

impl<const C: usize, const D: usize> VuCore<C, D> {
    pub(crate) fn image(&mut self) -> Vec<u8> {
        let epoch = self.epoch;
        let mut bytes = alloc::vec![0; C + D + 1024];
        self.state(&mut Stream::Write(&mut bytes)).unwrap();
        self.epoch = epoch; // The code is the same.
        bytes
    }
    fn shuffle(&mut self, random: &mut Random) {
        self.vf.as_flattened_mut()[4..].fill_with(|| random.number());
        self.acc.fill_with(|| random.number());
        self.vi[1..].fill_with(|| random.next() as u16);
        [self.q, self.i, self.p] = core::array::from_fn(|_| random.number());
        self.top = random.below(1024) as u16;
        self.itop = random.below(1024) as u16;
        // Mostly a STATUS that vector operations could have left.
        let mask = random.one(&[0x3c0, 0x3c0, 0x3c0, 0x3c0, 0x3c0, 4095]);
        self.flags = Flags::new(0, 0, random.next() & 0xffffff);
        self.flags.set_mac(random.next() as u16);
        let status = random.next() as u16 & mask | self.flags.status() & 15;
        self.flags.set_status(status);
    }
}

#[test]
fn upper_instructions_match_the_reference_for_every_mask_and_format_edge() {
    let mut random = Random(19);
    let mut slow = Vu0::default();
    let mut fast = Vu0::default();
    for round in 0..160 {
        slow.shuffle(&mut random);
        if round < 3 {
            let edges = [0, 0x80000000, 0x7fffff, 0x807fffff, 0x7fffffff, 0xffffffff];
            slow.vf[1] = core::array::from_fn(|l| edges[(l + round) % 6]);
            slow.vf[2] = core::array::from_fn(|l| edges[(l + round + 3) % 6]);
        }
        fast.restore(slow.registers());
        for f in 0..128 {
            for dst in [0, 1, 3, 32] {
                if dst < 32 && f >= 60 {
                    continue;
                }
                let op = if dst == 32 {
                    60 | (f & 3) | ((f & !3) << 4)
                } else {
                    f | (dst << 6)
                };
                for mask in 0..16 {
                    let t = if f & 1 == 0 { 2 } else { 3 };
                    let w = mask << 21 | t << 16 | 1 << 11 | op;
                    let Some((run, args)) = upper_op(w) else {
                        continue;
                    };
                    let saved = slow.registers();
                    assert_eq!(slow.upper(w), Ok(()), "{w:x}");
                    let since = fast.flags.since;
                    fast.flags.since = run(&mut fast, args, &[], since);
                    if sets_mac(w) {
                        fast.flags.odd &= !15;
                    }
                    fast.vf[0] = ZERO;
                    let state = |vu: &Vu0| (vu.vf, vu.acc, vu.flags, vu.vi);
                    assert_eq!(state(&slow), state(&fast), "{w:x}");
                    slow.restore(saved);
                    fast.restore(saved);
                }
            }
        }
    }
}

#[test]
fn min_max_preserve_the_selected_bits_and_flags() {
    let mut vu = Vu0::default();
    vu.vf[1] = [0x80000000, 0x512a, 0x7f804567, 0xbf800000];
    vu.vf[2] = [0x00000000, 0x4567, 0x7f800000, 0x80000001];
    vu.vf[3] = [1, 2, 3, 4];
    vu.flags = Flags::new(0x5555, 0xaaa, 0);
    let xyzw = 15 << 21 | 2 << 16 | 1 << 11 | 3 << 6;
    let yz = 6 << 21 | 1 << 16 | 1 << 11 | 3 << 6;
    for op in [0x2b, 0x2f] {
        vu.macro_op(yz | op).unwrap();
        assert_eq!(vu.vf[3], [1, 0x512a, 0x7f804567, 4]);
    }
    vu.upper(xyzw | 0x2b).unwrap();
    assert_eq!(vu.vf[3], [0, 0x4567, 0x7f804567, 0x80000001]);
    vu.macro_op(xyzw | 0x15).unwrap(); // MINIy
    assert_eq!(vu.vf[3], [0x4567, 0x4567, 0x4567, 0xbf800000]);
    vu.i = 0x80000000;
    vu.macro_op(xyzw | 0x1d).unwrap(); // MAXi
    assert_eq!(vu.vf[3], [vu.i, vu.i, 0x7f804567, vu.i]);
    assert_eq!((vu.flags.mac(), vu.flags.status()), (0x5555, 0xaaa));
}

#[test]
fn status_gathers_each_mac_nibble() {
    for mac in 0..=u16::MAX {
        let mut flags = Flags::new(0, 0x803f, 7);
        assert_eq!((flags.mac(), flags.status()), (0, 0x803f));
        flags.set_mac(mac);
        let lanes = (0..4).fold(0, |a, i| a | (u16::from((mac >> (i * 4)) & 15 != 0) << i));
        assert_eq!(flags.mac(), mac);
        assert_eq!(flags.status(), 0x8030 | lanes | lanes << 6);
        assert_eq!(flags.clip, 7);
    }
}

#[test]
fn sticky_flags_stay_and_the_others_follow_each_operation() {
    let mut vu = Vu0::default();
    vu.vf[1] = [1f32.to_bits(); 4];
    vu.vf[2] = [(-1f32).to_bits(); 4];
    let add = |s: u32, t: u32| 15 << 21 | t << 16 | s << 11 | 3 << 6 | 0x28;
    // Zero, a negative number and a positive one.
    for (w, status) in [(add(1, 2), 0x41), (add(2, 2), 0xc2), (add(1, 1), 0xc0)] {
        vu.macro_op(w).unwrap();
        assert_eq!(vu.control(16), status, "{w:x}");
    }
    // Even flags that no result has set.
    vu.set_control(16, 0x10f);
    assert_eq!(vu.control(16), 0x10f);
    vu.macro_op(add(1, 1)).unwrap();
    assert_eq!(vu.control(16), 0x100);
}

// Few registers, so that hazards, aliased operands and shadowed results
// are common. Branches stay close to their own address.
pub(crate) fn pair(random: &mut Random) -> u64 {
    if random.below(64) == 0 {
        return u64::from(random.next()) << 32 | u64::from(random.next());
    }
    let mut hi = random.below(16) << 21
        | random.below(5) << 16
        | random.below(5) << 11
        | random.below(5) << 6;
    hi |= match random.below(8) {
        0..=2 => 0,
        3..=5 => random.below(48),
        _ => {
            let f = random.below(48);
            60 | (f & 3) | (f & !3) << 4
        }
    };
    if random.below(3) == 0 {
        hi = 0x2ff;
    }
    hi |= u32::from(random.below(24) == 0) << 31
        | u32::from(random.below(48) == 0) << 30
        | u32::from(random.below(8) == 0) << 29;
    let regs = random.below(16) << 21 | random.below(5) << 16 | random.below(5) << 11;
    let near = random.below(12).wrapping_sub(4) & 2047;
    let mut lo = match random.below(16) {
        0..=2 => 0x8000033c,
        3 => regs | near,
        4 => 1 << 25 | regs | near,
        5 => random.one(&[4, 5, 8, 9]) << 25 | regs | near,
        6 | 7 => {
            let sub = random.one(&[
                0x30, 0x31, 0x34, 0x35, 0x36, 0x37, 0x3c, 0x3d, 0x3e, 0x3f, 0x64, 0x68, 0x69,
            ]);
            0x8000003c | regs | (sub & !3) << 4 | sub & 3
        }
        8 => {
            let sub = 0x38 + random.below(4);
            0x8000003c | regs | (sub & !3) << 4 | sub & 3
        }
        9 => 0x80000000 | regs | random.below(5) << 6 | random.one(&[0x30, 0x31, 0x32, 0x34, 0x35]),
        10 => {
            let op = random.one(&[0x20, 0x21, 0x28, 0x29, 0x2c, 0x2d, 0x2e, 0x2f]);
            op << 25 | regs & 0x1fffff | near
        }
        11 => random.one(&[0x24, 0x25]) << 25 | regs & 0x1fffff,
        12 | 13 => (0x10 + random.below(13)) << 25 | random.next() & 0x1e0ffff | regs & 0x1f0000,
        14 if random.below(4) == 0 => 0x800006fc | regs,
        14 => (random.below(128) << 25) | regs | random.below(2048),
        _ => {
            let sub = random.one(&[
                0x40, 0x41, 0x42, 0x43, 0x70, 0x71, 0x72, 0x73, 0x76, 0x78, 0x79, 0x7a, 0x7b,
            ]);
            0x8000003c | regs | (sub & !3) << 4 | sub & 3
        }
    };
    if lo >> 25 == 0x15 && random.below(8) != 0 {
        lo &= !(1 << 21 | 1 << 10); // Keep out of the flags of the divider.
    }
    u64::from(hi) << 32 | u64::from(lo)
}

fn programs<const C: usize, const D: usize, const N: usize>(seed: u32, rounds: usize) {
    let mut random = Random(seed);
    let mut cache = alloc::boxed::Box::<PairCache<C, D, N>>::default();
    let mut slow = alloc::boxed::Box::<VuCore<C, D>>::default();
    let mut fast = alloc::boxed::Box::<VuCore<C, D>>::default();
    let mut issued = 0;
    for round in 0..rounds {
        // Code changes under a warm cache. Registers and data carry over.
        // Without E bits, half of the programs mostly end up in loops.
        let bits = if round % 2 == 0 { u64::MAX } else { !END };
        let start = random.next() as usize % (C / 8);
        for n in 0..48 {
            let at = (start + n) * 8 % C;
            let pair = pair(&mut random) & bits;
            slow.code_mut()[at..at + 8].copy_from_slice(&pair.to_le_bytes());
        }
        *fast.code_mut() = *slow.code();
        // Loops soon repeat themselves, so start more than once.
        for run in 0..36 {
            if run % 12 == 0 || !slow.running {
                slow.shuffle(&mut random);
                if random.below(2) == 0 {
                    slow.vi[1..].fill_with(|| start as u16 + random.below(48) as u16);
                }
                for n in 0..32 {
                    let at = random.next() as usize % D / 16 * 16 + 4 * (n % 4);
                    slow.data[at..at + 4].copy_from_slice(&random.number().to_le_bytes());
                }
                fast.data = slow.data;
                slow.start(start as u16);
                fast.restore(slow.registers());
                (fast.top, fast.itop) = (slow.top, slow.itop);
            }
            let limit = random.one(&[1, 1, 2, 3, 7, 19, 60, 400]);
            let hold = random.below(3) == 0;
            let mut used = 0;
            let mut event = Ok(None);
            while used < limit && slow.running && event == Ok(None) {
                if hold && slow.next_is_kick() {
                    break;
                }
                event = slow.step_scalar();
                used += 1;
            }
            issued += used;
            if hold {
                let event = event.map(|kick| assert_eq!(kick, None));
                assert_eq!(fast.run_to_kick(&mut cache, limit), (used, event));
            } else {
                assert_eq!(fast.run_cached(&mut cache, limit), (used, event));
            }
            assert!(slow.image() == fast.image(), "at {:x}", slow.pc);
            slow.running &= event.is_ok();
            // Someone else may write to the micro memory between two runs.
            if random.below(16) == 0 {
                let at = (start + random.below(48) as usize) * 8 % C;
                let pair = pair(&mut random).to_le_bytes();
                slow.code_mut()[at..at + 8].copy_from_slice(&pair);
                fast.code_mut()[at..at + 8].copy_from_slice(&pair);
            }
        }
    }
    assert!(issued as usize > rounds * 400, "{issued}");
}

#[test]
fn decoded_programs_match_the_reference() {
    programs::<4096, 4096, 512>(1, 1500);
    programs::<16384, 16384, 2048>(2, 300);
    // Distinct addresses may share an entry.
    programs::<4096, 4096, 16>(3, 200);
}

#[test]
fn cores_can_take_turns_with_one_cache() {
    let mut cache = alloc::boxed::Box::<Vu0Cache>::default();
    for n in 0..4 {
        let mut vu = Vu0::default();
        // IADDIU VI1,VI0,n in a line of its own, E and its delay slot.
        let pairs = [0x2ff_10010000 | u64::from(n), NOP | END, NOP];
        let code = pairs.map(u64::to_le_bytes);
        vu.code_mut()[..24].copy_from_slice(code.as_flattened());
        vu.start(0);
        assert_eq!(vu.run_cached(&mut cache, 8), (3, Ok(None)));
        assert_eq!(vu.vi[1], n);
    }
}

#[test]
fn a_changed_pair_leaves_no_line_that_held_it() {
    let mut cache = alloc::boxed::Box::<Vu0Cache>::default();
    let mut fast = Vu0::default();
    let mut slow = Vu0::default();
    let write = |fast: &mut Vu0, slow: &mut Vu0, at: usize, pair: u64| {
        for vu in [fast, slow] {
            vu.code_mut()[8 * at..][..8].copy_from_slice(&pair.to_le_bytes());
        }
    };
    // The longest line has 15 pairs, a branch and its delay slot.
    let add = |n: usize| 0x2ff_10010800 | n as u64; // IADDIU VI1,VI1,n
    for n in 0..17 {
        write(&mut fast, &mut slow, n, add(1 << (n % 11)));
    }
    write(&mut fast, &mut slow, 15, 0x2ff_40000000 | (40 - 16));
    write(&mut fast, &mut slow, 40, NOP | END);
    write(&mut fast, &mut slow, 41, NOP);
    for changed in (0..17).filter(|n| *n != 15) {
        let mut run = |fast: &mut Vu0, slow: &mut Vu0, start: usize| {
            for vu in [&mut *fast, &mut *slow] {
                vu.start(start as u16);
            }
            let mut cycles = 0;
            while slow.running {
                assert_eq!(slow.step_scalar(), Ok(None));
                cycles += 1;
            }
            assert_eq!(fast.run_cached(&mut cache, 100), (cycles, Ok(None)));
            assert!(slow.image() == fast.image(), "{changed} from {start}");
        };
        run(&mut fast, &mut slow, 0);
        write(&mut fast, &mut slow, changed, add(3 + 5 * changed));
        // A run that starts at the new pair decodes it before the line.
        run(&mut fast, &mut slow, changed);
        run(&mut fast, &mut slow, 0);
    }
}

#[test]
fn a_rewound_run_keeps_only_its_first_cycles() {
    let mut random = Random(5);
    let mut cache = alloc::boxed::Box::<Vu0Cache>::default();
    let mut vu = Vu0::default();
    let mut expected = Vu0::default();
    for round in 0..3000 {
        for at in (0..64 * 8).step_by(8) {
            vu.code_mut()[at..at + 8].copy_from_slice(&pair(&mut random).to_le_bytes());
        }
        vu.shuffle(&mut random);
        vu.data.fill_with(|| random.next() as u8);
        vu.start(random.below(48) as u16);
        *expected.code_mut() = *vu.code();
        expected.data = vu.data;
        expected.restore(vu.registers());
        (expected.top, expected.itop) = (vu.top, vu.itop);
        let limit = 1 + random.below(40);
        let mut left = limit;
        let before = vu.data;
        vu.mark();
        // The run may come in parts, and stops before the first event.
        let mut done = 0;
        let mut whole = round % 4 == 0;
        while left != 0 && vu.running {
            let part = 1 + random.below(left);
            let (n, event) = vu.run_cached(&mut cache, part);
            left -= n;
            if event != Ok(None) {
                done += n - 1;
                whole = false;
                break;
            }
            done += n;
        }
        // Every changed quadword is on record, and intervals can wrap.
        for (n, old) in before.as_chunks::<16>().0.iter().enumerate() {
            let stored = vu.quads(n as u16, 1, true).is_empty();
            assert!(stored || vu.data[16 * n..][..16] == *old);
            assert!(!stored || vu.touched(n, 1) && vu.touched(n + 250, 7));
        }
        let first = random.below(256) as usize;
        let len = random.below(256) as usize;
        let any = (first..first + len).any(|n| vu.touched(n, 1));
        assert_eq!(vu.touched(first, len), any);
        // A run of quadwords ends with the memory, or before a changed one.
        let piece = &vu.data.as_chunks().0[first..256.min(first + len)];
        let old = (first..first + piece.len())
            .take_while(|&n| !vu.quads(n as u16, 1, true).is_empty())
            .count();
        let at = (first + 256 * random.below(4) as usize) as u16;
        assert_eq!(vu.quads(at, len, false), piece);
        assert_eq!(vu.quads(at, len, true), &piece[..old]);
        // An outside write elsewhere may as well have come first.
        if round % 2 == 0 {
            for _ in 0..8 {
                let n = random.below(256) as usize;
                if !vu.touched(n, 1) {
                    let value = random.next().to_le_bytes();
                    vu.data[16 * n..][..4].copy_from_slice(&value);
                    expected.data[16 * n..][..4].copy_from_slice(&value);
                }
            }
        }
        let keep = if whole {
            vu.unmark();
            done
        } else {
            let keep = random.below(done + 1);
            vu.rewind(&mut cache, keep);
            keep
        };
        for _ in 0..keep {
            assert_eq!(expected.step_scalar(), Ok(None));
        }
        assert!(vu.image() == expected.image(), "round {round}");
    }
}

#[test]
fn flag_readers_in_the_next_line_observe_the_previous_tail() {
    let mut cache = alloc::boxed::Box::<Vu0Cache>::default();
    for slot in 0..3 {
        let mut vu = Vu0::default();
        vu.vi[7] = 0xffff;
        // A branch and delay slot end the first line. Put the ADD exactly
        // four cycles before FMAND, so its MAC must cross the line boundary.
        let mut pairs = [NOP; 12];
        pairs[3] = 0x2ff_40000002; // B to pair 6
        pairs[1 + slot] = 0x01e00068_00000000 | (pairs[1 + slot] & 0xffffffff);
        pairs[6 + slot] = 0x2ff_34023800; // FMAND VI2, VI7
        pairs[10] |= END;
        vu.code_mut()[..96].copy_from_slice(pairs.map(u64::to_le_bytes).as_flattened());
        // Prime the second line. A miss would settle the first line
        // unconditionally, hiding a missing flag dependency.
        vu.start(6);
        assert_eq!(vu.run_cached(&mut cache, 16), (6, Ok(None)));
        assert_eq!(vu.vi[2], 0);
        vu.start(0);
        assert_eq!(vu.run_cached(&mut cache, 16), (11, Ok(None)));
        assert_eq!(vu.vi[2], 14, "reader in slot {slot}");
    }
}

#[test]
fn efu_packs_intermediate_sums_and_preserves_p_on_wait() {
    let mut vu = Vu1::default();
    for (op, x, expected) in [
        (0x73c, 0x3fc90fdb, 0x40ecded9), // ESADD
        (0x73d, 0x3f800000, 0x3eaaaaab), // ERSADD
        (0x73e, 0x7fffffff, 0x5fb504f3), // ELENG
        (0x73f, 0x7fffffff, 0x1f3504f3), // ERLENG
        (0x77e, 0x3fffffff, 0x40fffffe), // ESUM
        (0x7bc, 0xffffffff, 0x5fb504f3), // ESQRT
        (0x7bd, 0x7f800001, 0x1f800000), // ERSQRT
        (0x7be, 0x80000000, 0xffffffff), // ERCPR
    ] {
        vu.vf[1] = [x; 4];
        vu.lower(0x80000800 | op, vu.flags).unwrap();
        assert_eq!(vu.p, expected, "{op:x}");
    }
    vu.p = 0x80000001;
    vu.lower(0x800007bf, vu.flags).unwrap();
    assert_eq!(vu.p, 0x80000001);
}

#[test]
fn efu_elementary_functions_select_their_input_lanes() {
    let mut vu = Vu1::default();
    vu.vf[1] = [0x3f800000, 0x40000000, 0x40400000, 0x3fc90fdb];
    for (op, expected) in [
        (0x77c, 0x3f8db70b),           // atan(y/x)
        (0x77d, 0x3f9fe0ba),           // atan(z/x)
        (0x7fc | 3 << 21, 0x3f800000), // sin(w)
        (0x7fd, 0x3f490fda),           // atan(x)
        (0x7fe, 0x3ebc5abf),           // exp(-x)
    ] {
        vu.p = 0xcccccccc;
        vu.lower(0x80000800 | op, vu.flags).unwrap();
        assert!(
            (unpack(vu.p) - unpack(expected)).abs() < 0.000003,
            "{op:x}: {:08x}",
            vu.p
        );
    }
}

#[test]
fn efu_coefficient_order_and_alignment_match_observed_words() {
    // Single-precision results observed by ps2autotests vu/lower/efu.
    // These cases distinguish a collapsed polynomial or prematurely
    // added offset from a sequence of products and accumulator writes.
    for (op, input, output) in [
        (0x74, [0x40800000, 0x40400000, 0, 0], 0x3f24bc7d),
        (0x75, [0x40800000, 0, 0x40000000, 0], 0x3eed6339),
        (0x7c, [0x40400000; 4], 0x3e126230),
        (0x7d, [0; 4], 0x33e60000),
        (0x7d, [0x80000000; 4], 0x33e60000),
        (0x7d, [0x00800000; 4], 0x33e60000),
        (0x7d, [0x3f800000; 4], 0x3f490fda),
        (0x7d, [0x3fc90fdb; 4], 0x3f807f4c),
        (0x7e, [0x3f800000; 4], 0x3ebc5abf),
        (0x7e, [0x40400000; 4], 0x3d4bed7f),
    ] {
        assert_eq!(super::efu::evaluate(op, input, 0), output, "{op:x}");
    }
}

#[test]
fn quadword_masks_survive_paired_reads_and_rewinds() {
    let mut cache = alloc::boxed::Box::<Vu0Cache>::default();
    // LQ/SQ, LQI/SQI and LQD/SQD. VI1 wraps on a pre-decrement
    // or a negative offset. The upper ADD reads the old VF2.
    for (lq, sq) in [
        (0x7ffu32, 0x02000000),
        (0x8000037c, 0x8000037d),
        (0x8000037e, 0x8000037f),
    ] {
        for mask in 0..16 {
            for upper in [0x2ffu64, 0x01e010e8] {
                let load = lq | mask << 21 | 2 << 16 | 1 << 11;
                let save = sq | mask << 21 | 1 << 16 | 2 << 11;
                let mut fast = Vu0::default();
                fast.vf[2] = [1.0f32.to_bits(), 2.0f32.to_bits(), 0x80000000, u32::MAX];
                for (i, byte) in fast.data.iter_mut().enumerate() {
                    *byte = i as u8;
                }
                let code = [
                    upper << 32 | u64::from(load),
                    0x2ff_00000000 | u64::from(save),
                    NOP | END,
                    NOP,
                ];
                for (dst, word) in fast.code_mut().as_chunks_mut::<8>().0.iter_mut().zip(code) {
                    dst.copy_from_slice(&word.to_le_bytes());
                }
                fast.start(0);
                let mut slow = Vu0::default();
                *slow.code_mut() = *fast.code();
                slow.data = fast.data;
                slow.restore(fast.registers());
                let before = fast.image();
                fast.mark();
                let (n, event) = fast.run_cached(&mut cache, 16);
                assert_eq!(event, Ok(None));
                assert!(!fast.running);
                for _ in 0..n {
                    assert_eq!(slow.step_scalar(), Ok(None));
                }
                assert!(fast.image() == slow.image(), "{load:#x}, upper {upper:#x}");
                fast.rewind(&mut cache, 0);
                assert!(fast.image() == before, "rewind {save:#x}");
            }
        }
    }
}

#[test]
fn fbrst_force_break_and_reset_have_different_restart_rules() {
    let mut v = Vu0::default();
    v.code_mut()[..8].copy_from_slice(&NOP.to_le_bytes());
    v.vi[1] = 42;
    v.set_control(18, 0xfeed);
    v.start(0);
    v.step_scalar().unwrap();
    v.set_control(28, 0xd);
    assert!(!v.running);
    assert_eq!((v.control(28), v.control(29), v.pc), (12, 8, 1));
    // Force break leaves memory and register contents observable.
    let mut restored = Vu0::default();
    restored.state(&mut Stream::Read(&v.image())).unwrap();
    assert_eq!((restored.control(28), restored.control(29)), (12, 8));
    restored.set_control(28, 0);
    assert_eq!(restored.control(29), 8);
    restored.start_at_entry(0);
    assert_eq!(restored.control(29), 1);
    restored.set_control(28, 0xffff);
    assert_eq!((restored.control(28), restored.control(29)), (0, 0));
    assert_eq!(restored.control(18), 0);
    assert_eq!(restored.vi[1], 42);
    assert_eq!(&restored.code()[..8], &NOP.to_le_bytes());
}

#[test]
fn fbrst_debug_stops_after_the_issued_pair_even_with_a_warm_cache() {
    let mut cache = alloc::boxed::Box::<Vu0Cache>::default();
    for (bit, enable, status) in [(60, 4, 2), (59, 8, 4)] {
        let mut v = Vu0::default();
        let add = 0x2ff_10010801;
        let pairs = [NOP, add | 1u64 << bit, add, NOP | END, NOP];
        v.code_mut()[..40].copy_from_slice(pairs.map(u64::to_le_bytes).as_flattened());
        v.set_control(28, 12 ^ enable);
        v.start(0);
        assert_eq!(v.run_cached(&mut cache, 9), (5, Ok(None)));
        assert_eq!(v.vi[1], 2);
        v.set_control(28, enable);
        v.start(0);
        v.mark();
        assert_eq!(v.run_cached(&mut cache, 9), (2, Ok(None)));
        assert_eq!((v.control(29), v.pc, v.vi[1]), (status, 2, 3));
        v.rewind(&mut cache, 1);
        assert_eq!((v.control(29), v.pc, v.vi[1]), (1, 1, 2));
        v.step_scalar().unwrap();
        assert_eq!((v.control(29), v.pc, v.vi[1]), (status, 2, 3));
    }
}

#[test]
fn fbrst_branch_break_preserves_the_delay_pair_across_a_save() {
    let mut cache = alloc::boxed::Box::<Vu0Cache>::default();
    // B +3, and IBNE vi0,vi0,+3 (not taken).
    for (op, resume) in [(0x40000003u64, 4), (0x52000003, 2)] {
        let mut v = Vu0::default();
        let code = [
            (1 << 59) | 0x2ff_00000000 | op,
            0x2ff_10010007,
            NOP | END,
            NOP,
            NOP | END,
            NOP,
        ];
        v.code_mut()[..48].copy_from_slice(code.map(u64::to_le_bytes).as_flattened());
        v.set_control(28, 8);
        v.start(0);
        v.step_scalar().unwrap();
        assert_eq!(v.control(29), 1);
        let mut saved = Vu0::default();
        saved.state(&mut Stream::Read(&v.image())).unwrap();
        assert_eq!(saved.run_cached(&mut cache, 8), (1, Ok(None)));
        assert_eq!((saved.control(29), saved.pc, saved.vi[1]), (4, resume, 7));
        saved.start(saved.pc);
        assert_eq!(saved.run_cached(&mut cache, 8), (2, Ok(None)));
        assert_eq!(saved.control(29), 0);
    }
}

#[test]
fn consecutive_full_transfers_keep_order_and_partial_rewinds() {
    let mut cache = alloc::boxed::Box::<Vu0Cache>::default();
    for store in [false, true] {
        for (offset, second) in [(0x7ff, 0), (1, 0x400), (0x3ff, 0x7ff), (0, 1)] {
            for vf in [1, 2, 31] {
                let word = |base: u64, reg: u64, imm: u64| {
                    let (s, t) = if store { (reg, base) } else { (base, reg) };
                    0x2ff_01e00000 | (u64::from(store) << 25) | t << 16 | s << 11 | imm
                };
                for cut in 0..=2 {
                    let mut v = Vu0::default();
                    let pairs = v.code_mut().as_chunks_mut::<8>().0;
                    pairs[0] = word(3, 1, offset).to_le_bytes();
                    pairs[1] = word(4, vf, second).to_le_bytes();
                    pairs[2] = (NOP | END).to_le_bytes();
                    v.vi[4] = u16::MAX;
                    v.vf[1] = [45; 4];
                    v.vf[2] = [19; 4];
                    v.vf[31] = [73; 4];
                    for (i, bytes) in v.data.as_chunks_mut::<16>().0.iter_mut().enumerate() {
                        bytes.copy_from_slice(&((i + 100) as u128).to_le_bytes());
                    }
                    v.start(0);
                    let mut single = Vu0::default();
                    *single.code_mut() = *v.code();
                    single.data = v.data;
                    single.restore(v.registers());
                    v.mark();
                    assert_eq!(v.run_cached(&mut cache, 2), (2, Ok(None)));
                    for _ in 0..cut {
                        assert_eq!(single.step_scalar(), Ok(None));
                    }
                    let prefix = single.image();
                    for _ in cut..2 {
                        assert_eq!(single.step_scalar(), Ok(None));
                    }
                    assert!(v.image() == single.image());
                    v.rewind(&mut cache, cut);
                    assert!(v.image() == prefix);
                }
            }
        }
    }
}

#[test]
fn maximum_budget_still_issues_the_end_pair_and_its_delay_slot() {
    let mut cache = alloc::boxed::Box::<Vu0Cache>::default();
    let mut vu = Vu0::default();
    let code = [NOP | END, 0x2ff_1001002a].map(u64::to_le_bytes);
    vu.code_mut()[..16].copy_from_slice(code.as_flattened());
    for _ in 0..2 {
        vu.vi[1] = 0;
        vu.start(0);
        assert_eq!(vu.run_cached(&mut cache, u32::MAX), (2, Ok(None)));
        assert_eq!(vu.vi[1], 42);
        assert!(!vu.running);
    }
}

#[test]
fn short_budgets_keep_the_flag_and_write_pipelines_in_order() {
    let mut cache = alloc::boxed::Box::<Vu0Cache>::default();
    let mut fast = Vu0::default();
    let mut slow = Vu0::default();
    // One ADD and its consumer, then FMAND reads older MAC flags.
    // Prime every suffix, so even a one-cycle budget sees a known line.
    let mut pairs = [NOP; 12];
    pairs[0] = 0x01e00068_8000033c;
    pairs[1] = 0x01e008a8_8000033c;
    pairs[3] = 0x2ff_34033800;
    pairs[4] = 0x2ff_34043800;
    pairs[10] |= END;
    for vu in [&mut fast, &mut slow] {
        vu.code_mut()[..96].copy_from_slice(pairs.map(u64::to_le_bytes).as_flattened());
        vu.vi[7] = 0xffff;
    }
    for pc in 0..12 {
        fast.start(pc);
        let _ = fast.run_cached(&mut cache, 1);
    }
    for budget in [1, 2, 3, 4, 8] {
        fast.restore(slow.registers());
        fast.start(0);
        slow.start(0);
        // Do not serialize until the end. A snapshot rotates the pipe.
        for limit in [1, 1, budget, 1, 2, 3, 20] {
            let mut used = 0;
            while used < limit && slow.running {
                assert_eq!(slow.step_scalar(), Ok(None));
                used += 1;
            }
            assert_eq!(fast.run_cached(&mut cache, limit), (used, Ok(None)));
        }
        assert!(!slow.running);
        assert!(fast.image() == slow.image(), "budget {budget}");
    }
}
