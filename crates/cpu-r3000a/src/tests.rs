use crate::{Bus, BusFault, Cpu, Step, Width};

const ENTRY: u32 = 0x1000;
const DATA: u32 = 0xffff_fff8;
const RFE: u32 = 0x4200_0010;

#[test]
fn direct_ram_checks_the_board_window_before_applying_the_mirror() {
    const RAM: u32 = 2 << 20;
    for alias in [0, 0x8000_0000, 0xa000_0000] {
        for window in [RAM, 2 * RAM, 4 * RAM] {
            assert_eq!(
                crate::direct_ram_offset::<RAM>(alias + window - 1, window),
                Some(RAM as usize - 1)
            );
            assert_eq!(
                crate::direct_ram_offset::<RAM>(alias + window, window),
                None
            );
        }
    }
    for addr in [
        0x2000_0000,
        0x4000_0000,
        0x6000_0000,
        0xc000_0000,
        0xe000_0000,
        0xbf80_1810,
    ] {
        assert_eq!(crate::direct_ram_offset::<RAM>(addr, 4 * RAM), None);
    }
}

const fn i(op: u32, rs: u32, rt: u32, imm: i16) -> u32 {
    (op << 26) | (rs << 21) | (rt << 16) | imm as u16 as u32
}

const fn r(rs: u32, rt: u32, rd: u32, shift: u32, func: u32) -> u32 {
    (rs << 21) | (rt << 16) | (rd << 11) | (shift << 6) | func
}

const fn cop(rs: u32, rt: u32, rd: u32) -> u32 {
    (0x10 << 26) | (rs << 21) | (rt << 16) | (rd << 11)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Access {
    Read(u32, Width),
    Write(u32, Width, u32),
    Masked(u32, u32, u8),
    Discarded(u32, Width),
}

struct Probe<'a> {
    origin: u32,
    code: &'a [u32],
    fetches: usize,
    fetch_fault: Option<BusFault>,
    accesses: usize,
    last: Option<Access>,
    data_fault: Option<BusFault>,
    /// Isolated stores accepted, or `None` to refuse them.
    isolated: Option<usize>,
}

fn boot(origin: u32, code: &[u32]) -> (Cpu, Probe<'_>) {
    let probe = Probe {
        origin,
        code,
        fetches: 0,
        fetch_fault: None,
        accesses: 0,
        last: None,
        data_fault: None,
        isolated: None,
    };
    (Cpu::new(origin), probe)
}

impl Probe<'_> {
    fn access(&mut self, access: Access) -> Result<(), BusFault> {
        self.accesses += 1;
        self.last = Some(access);
        self.data_fault.map_or(Ok(()), Err)
    }

    fn run(&mut self, cpu: &mut Cpu, n: usize) {
        for _ in 0..n {
            let pc = cpu.pc();
            assert_eq!(cpu.step(self), Step::Retired, "pc={pc:#010x}");
        }
    }
}

impl Bus for Probe<'_> {
    fn fetch32(&mut self, addr: u32) -> Result<u32, BusFault> {
        self.fetches += 1;
        assert_eq!(addr & 3, 0);
        if let Some(fault) = self.fetch_fault {
            return Err(fault);
        }
        self.code
            .get((addr.wrapping_sub(self.origin) >> 2) as usize)
            .copied()
            .ok_or(BusFault::Unmapped)
    }

    fn read(&mut self, addr: u32, width: Width) -> Result<u32, BusFault> {
        self.access(Access::Read(addr, width))?;
        let word = [0x4433_2211u32, 0x8877_6655]
            .get((addr.wrapping_sub(DATA) >> 2) as usize)
            .copied()
            .ok_or(BusFault::Unmapped)?;
        let mask = match width {
            Width::Byte => 0xff,
            Width::Half => 0xffff,
            Width::Word => u32::MAX,
        };
        Ok((word >> ((addr & 3) * 8)) & mask)
    }

    fn write(&mut self, addr: u32, width: Width, value: u32) -> Result<(), BusFault> {
        self.access(Access::Write(addr, width, value))
    }

    fn write_masked32(&mut self, aligned: u32, value: u32, lanes: u8) -> Result<(), BusFault> {
        self.access(Access::Masked(aligned, value, lanes))
    }

    fn read_discarded(&mut self, addr: u32, width: Width) -> Result<(), BusFault> {
        self.access(Access::Discarded(addr, width))
    }

    fn isolated_store(&mut self, _addr: u32) -> Result<(), BusFault> {
        let count = self.isolated.as_mut().ok_or(BusFault::Unsupported)?;
        *count += 1;
        Ok(())
    }
}

#[test]
fn shifts_use_five_bits_and_immediates_extend_by_operation() {
    for (word, expected) in [
        (r(0, 2, 3, 4, 0x00), 0x110),
        (r(0, 2, 3, 4, 0x02), 0x0800_0001),
        (r(0, 2, 3, 4, 0x03), 0xf800_0001),
        (r(1, 2, 3, 0, 0x04), 0x110),
        (r(1, 2, 3, 0, 0x06), 0x0800_0001),
        (r(1, 2, 3, 0, 0x07), 0xf800_0001),
        (r(2, 1, 3, 0, 0x2a), 1),
        (r(2, 1, 3, 0, 0x2b), 0),
        (i(0x08, 1, 3, -37), u32::MAX),
        (i(0x09, 0, 3, i16::MIN), 0xffff_8000),
        (i(0x0a, 1, 3, -1), 0),
        (i(0x0b, 1, 3, -1), 1),
        (i(0x0c, 2, 3, -1), 0x11),
        (i(0x0d, 2, 3, i16::MIN), 0x8000_8011),
        (i(0x0e, 2, 3, -1), 0x8000_ffee),
        (i(0x0f, 0, 3, i16::MIN), 0x8000_0000),
    ] {
        let code = [word];
        let (mut cpu, mut bus) = boot(ENTRY, &code);
        cpu.set_reg(0, u32::MAX);
        cpu.set_reg(1, 36);
        cpu.set_reg(2, 0x8000_0011);
        bus.run(&mut cpu, 1);
        assert_eq!(cpu.reg(3), expected, "opcode={word:#010x}");
        assert_eq!(cpu.reg(0), 0);
    }
}

#[test]
fn multiply_divide_boundaries_reach_both_result_registers() {
    for (func, n, d, hi, lo) in [
        (0x18, 0xffff_fffe, 3, u32::MAX, 0xffff_fffa),
        (0x18, 0x8000_0000, 0x8000_0000, 0x4000_0000, 0),
        (0x19, u32::MAX, u32::MAX, 0xffff_fffe, 1),
        (0x1a, 0xffff_fff9, 3, u32::MAX, 0xffff_fffe),
        (0x1a, 7, 0xffff_fffd, 1, 0xffff_fffe),
        (0x1a, 0x8000_0000, u32::MAX, 0, 0x8000_0000),
        (0x1a, 0x8000_0000, 0, 0x8000_0000, 1),
        (0x1a, 0, 0, 0, u32::MAX),
        (0x1b, 123, 0, 123, u32::MAX),
        (0x1b, u32::MAX, 2, 1, 0x7fff_ffff),
    ] {
        let code = [
            r(1, 0, 0, 0, 0x11),
            r(2, 0, 0, 0, 0x13),
            r(1, 2, 0, 0, func),
            r(0, 0, 3, 0, 0x10),
            r(0, 0, 4, 0, 0x12),
        ];
        let (mut cpu, mut bus) = boot(ENTRY, &code);
        cpu.set_reg(1, n);
        cpu.set_reg(2, d);
        bus.run(&mut cpu, 2);
        assert_eq!((cpu.hi(), cpu.lo()), (n, d));
        bus.run(&mut cpu, 3);
        assert_eq!((cpu.reg(3), cpu.reg(4)), (hi, lo));
    }
}

#[test]
fn signed_overflow_traps_before_write_even_for_zero_destination() {
    for (word, n) in [
        (r(1, 2, 3, 0, 0x20), 0x7fff_ffff),
        (r(1, 2, 0, 0, 0x22), 0x8000_0000),
        (i(0x08, 1, 3, 1), 0x7fff_ffff),
    ] {
        let code = [word];
        let (mut cpu, mut bus) = boot(ENTRY, &code);
        cpu.set_reg(1, n);
        cpu.set_reg(2, 1);
        cpu.set_reg(3, 17);
        assert_eq!(cpu.step(&mut bus), Step::Exception(12));
        assert_eq!((cpu.reg(0), cpu.reg(3)), (0, 17));
        assert_eq!((cpu.cp0(13), cpu.cp0(14)), (12 << 2, ENTRY));
        assert_eq!(cpu.pc(), 0x8000_0080);
    }
}

#[test]
fn loads_at_end_of_address_space_extend_after_the_delay() {
    for (op, offset, width, expected) in [
        (0x20, -1, Width::Byte, 0xffff_ff88),
        (0x24, -1, Width::Byte, 0x88),
        (0x21, -2, Width::Half, 0xffff_8877),
        (0x25, -2, Width::Half, 0x8877),
        (0x23, -4, Width::Word, 0x8877_6655),
    ] {
        let code = [
            i(op, 0, 2, offset),
            r(2, 0, 3, 0, 0x21),
            r(2, 0, 4, 0, 0x21),
        ];
        let (mut cpu, mut bus) = boot(ENTRY, &code);
        cpu.set_reg(2, 13);
        bus.run(&mut cpu, 1);
        assert_eq!(bus.last, Some(Access::Read(offset as i32 as u32, width)));
        assert_eq!(cpu.reg(2), 13);
        bus.run(&mut cpu, 2);
        assert_eq!(
            (cpu.reg(2), cpu.reg(3), cpu.reg(4)),
            (expected, 13, expected)
        );
        assert_eq!(bus.accesses, 1);
    }
}

#[test]
fn loads_cancel_only_on_a_successful_write_to_the_same_register() {
    let code = [
        i(0x23, 0, 2, -8),
        i(0x23, 0, 2, -4),
        r(2, 0, 3, 0, 0x21),
        i(0x23, 0, 2, -8),
        i(0x09, 2, 2, -1),
        i(0x23, 0, 2, -8),
        i(0x23, 0, 2, -7),
    ];
    let (mut cpu, mut bus) = boot(ENTRY, &code);
    cpu.set_reg(2, 0x1234);
    bus.run(&mut cpu, 2);
    assert_eq!(cpu.reg(2), 0x1234);
    bus.run(&mut cpu, 1);
    assert_eq!((cpu.reg(2), cpu.reg(3)), (0x8877_6655, 0x1234));
    bus.run(&mut cpu, 2);
    assert_eq!(cpu.reg(2), 0x8877_6654);
    bus.run(&mut cpu, 1);
    assert_eq!(cpu.step(&mut bus), Step::Exception(4));
    assert_eq!((cpu.reg(2), cpu.cp0(8)), (0x4433_2211, DATA + 1));
    assert_eq!(cpu.cp0(14), ENTRY + 24);
    assert_eq!(bus.accesses, 4);
}

#[test]
fn scalar_stores_sample_old_operands_and_use_only_the_requested_width() {
    for (op, offset, width, value) in [
        (0x28, -1, Width::Byte, 0xdd),
        (0x29, -2, Width::Half, 0xccdd),
        (0x2b, -4, Width::Word, 0xaabb_ccdd),
    ] {
        let code = [i(0x23, 0, 2, -8), i(op, 0, 2, offset)];
        let (mut cpu, mut bus) = boot(ENTRY, &code);
        cpu.set_reg(2, 0xaabb_ccdd);
        bus.run(&mut cpu, 2);
        assert_eq!(
            bus.last,
            Some(Access::Write(offset as i32 as u32, width, value))
        );
        assert_eq!(cpu.reg(2), 0x4433_2211);
    }
}

#[test]
fn each_merge_lane_uses_one_aligned_word_transaction() {
    for (offset, lwl, lwr, swl, swr) in [
        (0, 0x11bb_ccdd, 0x4433_2211, (0xaa, 1), (0xaabb_ccdd, 15)),
        (1, 0x2211_ccdd, 0xaa44_3322, (0xaabb, 3), (0xbbcc_dd00, 14)),
        (
            2,
            0x3322_11dd,
            0xaabb_4433,
            (0x00aa_bbcc, 7),
            (0xccdd_0000, 12),
        ),
        (
            3,
            0x4433_2211,
            0xaabb_cc44,
            (0xaabb_ccdd, 15),
            (0xdd00_0000, 8),
        ),
    ] {
        for (op, expected) in [(0x22, lwl), (0x26, lwr)] {
            let code = [i(op, 1, 2, offset), 0];
            let (mut cpu, mut bus) = boot(ENTRY, &code);
            cpu.set_reg(1, DATA);
            cpu.set_reg(2, 0xaabb_ccdd);
            bus.run(&mut cpu, 2);
            assert_eq!(cpu.reg(2), expected);
            assert_eq!(bus.last, Some(Access::Read(DATA, Width::Word)));
            assert_eq!(bus.accesses, 1);
        }
        for (op, (value, lanes)) in [(0x2a, swl), (0x2e, swr)] {
            let code = [i(op, 1, 2, offset)];
            let (mut cpu, mut bus) = boot(ENTRY, &code);
            cpu.set_reg(1, DATA);
            cpu.set_reg(2, 0xaabb_ccdd);
            bus.run(&mut cpu, 1);
            assert_eq!(bus.last, Some(Access::Masked(DATA, value, lanes)));
            assert_eq!(bus.accesses, 1);
        }
    }
}

#[test]
fn paired_merges_forward_without_exposing_partial_writeback() {
    let left = i(0x22, 1, 2, 4);
    let right = i(0x26, 1, 2, 1);
    for (first, second, expected) in [
        (left, right, 0x5544_3322),
        (right, left, 0x5544_3322),
        (i(0x23, 1, 2, 0), i(0x26, 1, 2, 7), 0x4433_2288),
    ] {
        let code = [first, second, r(2, 0, 3, 0, 0x21)];
        let (mut cpu, mut bus) = boot(ENTRY, &code);
        cpu.set_reg(1, DATA);
        cpu.set_reg(2, 0xcafe_f00d);
        bus.run(&mut cpu, 2);
        assert_eq!(cpu.reg(2), 0xcafe_f00d);
        bus.run(&mut cpu, 1);
        assert_eq!((cpu.reg(2), cpu.reg(3)), (expected, 0xcafe_f00d));
    }
}

#[test]
fn jump_and_link_uses_delay_slot_region_and_wrapping_pc() {
    let code = [(3 << 26) | 5, r(31, 0, 2, 0, 0x21)];
    for (origin, target) in [(0x0fff_fffc, 0x1000_0014), (0xffff_fffc, 0x14)] {
        let (mut cpu, mut bus) = boot(origin, &code);
        bus.run(&mut cpu, 1);
        assert_eq!(cpu.pc(), origin.wrapping_add(4));
        assert_eq!(cpu.reg(31), origin.wrapping_add(8));
        bus.run(&mut cpu, 1);
        assert_eq!(cpu.pc(), target);
        assert_eq!(cpu.reg(2), origin.wrapping_add(8));
    }
}

#[test]
fn bcond_compares_before_linking_even_when_untaken() {
    for (rt, ra, taken) in [
        (16, u32::MAX, true),
        (16, 0, false),
        (17, u32::MAX, false),
        (17, 0, true),
    ] {
        let code = [i(0x23, 0, 31, -4), i(1, 31, rt, -2), r(31, 0, 2, 0, 0x21)];
        let (mut cpu, mut bus) = boot(ENTRY, &code);
        cpu.set_reg(31, ra);
        bus.run(&mut cpu, 3);
        assert_eq!(cpu.pc(), if taken { ENTRY } else { ENTRY + 12 });
        assert_eq!((cpu.reg(31), cpu.reg(2)), (ENTRY + 12, ENTRY + 12));
    }
}

#[test]
fn misaligned_jalr_target_faults_on_fetch_after_the_slot() {
    let code = [r(1, 0, 1, 0, 0x09), i(0x09, 1, 2, 7)];
    let (mut cpu, mut bus) = boot(ENTRY, &code);
    cpu.set_reg(1, 3);
    bus.run(&mut cpu, 2);
    assert_eq!(
        (cpu.pc(), cpu.reg(1), cpu.reg(2)),
        (3, ENTRY + 8, ENTRY + 15)
    );
    assert_eq!(cpu.step(&mut bus), Step::Exception(4));
    assert_eq!((cpu.cp0(8), cpu.cp0(13), cpu.cp0(14)), (3, 4 << 2, 3));
    assert_eq!(bus.fetches, 2);
    assert_eq!(cpu.step(&mut bus), Step::Exception(6));
    assert_eq!((cpu.cp0(8), cpu.cp0(14)), (3, 0x8000_0080));
}

#[test]
fn slot_exceptions_save_branch_state_and_rfe_pops_mode_not_pc() {
    for (branch, bev, flags, resume) in [
        (4, 0, 0xc000_0000, ENTRY + 20),
        (5, 1 << 22, 0x8000_0000, ENTRY + 12),
    ] {
        let code = [cop(4, 1, 12), i(branch, 0, 0, 3), 0x0c];
        let (mut cpu, mut bus) = boot(ENTRY, &code);
        cpu.set_reg(1, bev | 0x1b);
        bus.run(&mut cpu, 2);
        assert_eq!(cpu.step(&mut bus), Step::Exception(8));
        assert_eq!(cpu.cp0(6), resume);
        assert_eq!(cpu.cp0(12), bev | 0x2c);
        assert_eq!(cpu.cp0(13), flags | (8 << 2));
        assert_eq!(cpu.cp0(14), ENTRY + 4);
        let vector = if bev == 0 { 0x8000_0080 } else { 0xbfc0_0180 };
        assert_eq!(cpu.pc(), vector);
        let handler = [cop(0, 2, 14), r(2, 0, 3, 0, 0x21), r(2, 0, 0, 0, 8), RFE];
        let (_, mut bus) = boot(vector, &handler);
        bus.run(&mut cpu, 4);
        assert_eq!(cpu.cp0(12), bev | 0x2b);
        assert_eq!(
            (cpu.reg(2), cpu.reg(3), cpu.pc()),
            (ENTRY + 4, 0, ENTRY + 4)
        );
    }
}

#[test]
fn user_and_alignment_faults_precede_bus_side_effects() {
    for (op, base, offset, user, cause) in [
        (0x25, 0x1000, 1, false, 4),
        (0x29, 0x1000, 1, false, 5),
        (0x2b, 0x1000, 2, false, 5),
        (0x20, 0x7fff_ffff, 1, true, 4),
        (0x22, 0x8000_0000, 3, true, 4),
        (0x2e, 0x8000_0000, 3, true, 5),
    ] {
        let code = [cop(4, 1, 12), i(op, 2, 0, offset)];
        let (mut cpu, mut bus) = boot(ENTRY, &code);
        cpu.set_reg(1, if user { 2 } else { 0 });
        cpu.set_reg(2, base);
        bus.run(&mut cpu, 1);
        assert_eq!(cpu.step(&mut bus), Step::Exception(cause));
        assert_eq!(cpu.cp0(8), base.wrapping_add_signed(i32::from(offset)));
        assert_eq!(
            (cpu.cp0(13), cpu.cp0(14)),
            (u32::from(cause) << 2, ENTRY + 4)
        );
        assert_eq!(bus.accesses, 0);
    }
    let code = [cop(4, 1, 12), 0];
    let (mut cpu, mut bus) = boot(0x8000_0000, &code);
    cpu.set_reg(1, 2);
    bus.run(&mut cpu, 1);
    assert_eq!(cpu.step(&mut bus), Step::Exception(4));
    assert_eq!(cpu.cp0(8), 0x8000_0004);
    assert_eq!(bus.fetches, 1);
}

#[test]
fn unsupported_is_not_a_guest_trap_or_a_retirement() {
    for op in [0x23, 0x2b, 0x2a] {
        let code = [i(0x23, 0, 2, -8), i(op, 0, 2, -4)];
        let (mut cpu, mut bus) = boot(ENTRY, &code);
        bus.run(&mut cpu, 1);
        bus.data_fault = Some(BusFault::Unsupported);
        assert_eq!(cpu.step(&mut bus), Step::Unsupported);
        assert_eq!((cpu.pc(), cpu.reg(2), cpu.cp0(13)), (ENTRY + 4, 0, 0));
        bus.data_fault = Some(BusFault::Unmapped);
        assert_eq!(cpu.step(&mut bus), Step::Exception(7));
        assert_eq!(cpu.reg(2), 0x4433_2211);
        assert_eq!((cpu.cp0(13), cpu.cp0(14)), (7 << 2, ENTRY + 4));
    }
    let code = [i(4, 0, 0, 2)];
    let (mut cpu, mut bus) = boot(ENTRY, &code);
    bus.run(&mut cpu, 1);
    bus.fetch_fault = Some(BusFault::Unsupported);
    assert_eq!(cpu.step(&mut bus), Step::Unsupported);
    bus.fetch_fault = None;
    assert_eq!(cpu.step(&mut bus), Step::Exception(6));
    assert_eq!(cpu.cp0(13), 0xc000_0000 | (6 << 2));
    assert_eq!((cpu.cp0(6), cpu.cp0(14)), (ENTRY + 12, ENTRY));
}

#[test]
fn coprocessor_unusable_is_distinct_from_an_unimplemented_feature() {
    for (word, status, result) in [
        (cop(0, 0, 12), 2, Step::Exception(11)),
        (cop(0, 0, 0), 0, Step::Exception(10)),
        (0x4a00_0001, 0, Step::Exception(11)),
        (0x4a00_0001, 1 << 30, Step::Unsupported),
        (i(0x32, 0, 0, 0), 1 << 30, Step::Unsupported),
        (i(0x3a, 0, 0, 0), 1 << 30, Step::Unsupported),
        (i(0x22, 0, 0, -1), 1 << 16, Step::Unsupported),
        (i(0x2b, 0, 0, -4), 1 << 16, Step::Unsupported),
        (0xffff_ffff, 0, Step::Exception(10)),
        (0x0d, 0, Step::Exception(9)),
    ] {
        let code = [cop(4, 1, 12), word];
        let (mut cpu, mut bus) = boot(ENTRY, &code);
        cpu.set_reg(1, status);
        bus.run(&mut cpu, 1);
        assert_eq!(cpu.step(&mut bus), result);
        if result == Step::Exception(11) {
            assert_eq!(cpu.cp0(13), (((word >> 26) & 3) << 28) | (11 << 2));
        } else if result == Step::Unsupported {
            assert_eq!((cpu.cp0(12), cpu.pc()), (status, ENTRY + 4));
        }
        assert_eq!(bus.accesses, 0);
    }
}

#[test]
fn software_pending_bits_are_writable_but_other_cause_fields_are_not() {
    let code = [cop(4, 1, 13), cop(4, 2, 12), 0];
    let (mut cpu, mut bus) = boot(ENTRY, &code);
    cpu.set_reg(1, u32::MAX);
    cpu.set_reg(2, 0x101);
    bus.run(&mut cpu, 1);
    assert_eq!(cpu.cp0(13), 0x300);
    bus.run(&mut cpu, 1);
    assert_eq!(cpu.step(&mut bus), Step::Exception(0));
    assert_eq!(
        (cpu.cp0(12), cpu.cp0(13), cpu.cp0(14)),
        (0x104, 0x300, ENTRY + 8)
    );
    assert_eq!(bus.fetches, 2);
}

#[test]
fn power_on_enters_the_rom_vector_and_bev_routes_exceptions_into_rom() {
    let code = [0x0c];
    let mut cpu = Cpu::power_on();
    assert_eq!(
        (cpu.pc(), cpu.cp0(12), cpu.cp0(15)),
        (0xbfc0_0000, 1 << 22, 2)
    );
    let mut bus = boot(0xbfc0_0000, &code).1;
    assert_eq!(cpu.step(&mut bus), Step::Exception(8));
    assert_eq!((cpu.pc(), cpu.cp0(14)), (0xbfc0_0180, 0xbfc0_0000));
    assert_eq!(cpu.cp0(12), 1 << 22);
}

#[test]
fn isolated_stores_reach_the_cache_and_never_memory() {
    // SW, SH, SB, SWL and SWR while SR bit 16 is set; then a load, which
    // would read the cache and is refused.
    let code = [
        cop(4, 1, 12),
        i(0x2b, 0, 2, -8),
        i(0x29, 0, 2, -8),
        i(0x28, 0, 2, -7),
        i(0x2a, 0, 2, -7),
        i(0x2e, 0, 2, -5),
        i(0x23, 0, 2, -8),
    ];
    let (mut cpu, mut bus) = boot(ENTRY, &code);
    cpu.set_reg(1, 1 << 16);
    bus.isolated = Some(0);
    bus.run(&mut cpu, 6);
    assert_eq!((bus.isolated, bus.accesses), (Some(5), 0));
    assert_eq!(cpu.step(&mut bus), Step::Unsupported);
    // Alignment is still checked first.
    let code = [cop(4, 1, 12), i(0x2b, 0, 2, -6)];
    let (mut cpu, mut bus) = boot(ENTRY, &code);
    cpu.set_reg(1, 1 << 16);
    bus.isolated = Some(0);
    bus.run(&mut cpu, 1);
    assert_eq!(cpu.step(&mut bus), Step::Exception(5));
    assert_eq!(bus.isolated, Some(0));
}

#[test]
fn loads_into_r0_reach_the_bus_without_a_value() {
    // A load into r0 still reads the device: a read can have side effects.
    // The bus learns the value is discarded; LWL/LWR read the aligned word.
    for (op, at, width) in [
        (0x20, DATA + 1, Width::Byte),
        (0x24, DATA + 1, Width::Byte),
        (0x21, DATA + 2, Width::Half),
        (0x25, DATA + 2, Width::Half),
        (0x23, DATA, Width::Word),
        (0x22, DATA, Width::Word),
        (0x26, DATA, Width::Word),
    ] {
        let offset = (at - DATA) as i16 + i16::from(op == 0x22 || op == 0x26);
        let code = [i(op, 2, 0, offset)];
        let (mut cpu, mut bus) = boot(ENTRY, &code);
        cpu.set_reg(2, DATA);
        bus.run(&mut cpu, 1);
        assert_eq!(bus.last, Some(Access::Discarded(at, width)), "op={op:#x}");
        assert_eq!((bus.accesses, cpu.reg(0)), (1, 0));
    }
    // A misaligned discarded load still faults before the bus sees it, and a
    // refused one still raises a bus error.
    let code = [i(0x23, 2, 0, 2)];
    let (mut cpu, mut bus) = boot(ENTRY, &code);
    cpu.set_reg(2, DATA);
    assert_eq!(cpu.step(&mut bus), Step::Exception(4));
    assert_eq!(bus.accesses, 0);
    let code = [i(0x23, 2, 0, 0)];
    let (mut cpu, mut bus) = boot(ENTRY, &code);
    cpu.set_reg(2, DATA);
    bus.data_fault = Some(BusFault::Unsupported);
    assert_eq!(cpu.step(&mut bus), Step::Unsupported);
}

/// Counts commands; declines while `busy`.
struct Gte {
    commands: u32,
    busy: bool,
}

impl crate::Cop2 for Gte {
    fn read_data(&self, _: u8) -> u32 {
        0
    }
    fn write_data(&mut self, _: u8, _: u32) {}
    fn read_control(&self, _: u8) -> u32 {
        0
    }
    fn write_control(&mut self, _: u8, _: u32) {}
    fn command(&mut self, _: u32) -> bool {
        if self.busy {
            return false;
        }
        self.commands += 1;
        true
    }
}

#[test]
fn an_interrupt_at_a_gte_command_executes_it_and_leaves_epc_on_it() {
    const RTPS: u32 = 0x4a18_0001;
    // CU2 and IE with IP2 unmasked; a load whose delay slot is the command.
    let code = [cop(4, 1, 12), i(0x23, 0, 3, -8), RTPS, 0];
    let (mut cpu, mut bus) = boot(ENTRY, &code);
    cpu.set_reg(1, (1 << 30) | (1 << 10) | 1);
    let mut gte = Gte {
        commands: 0,
        busy: true,
    };
    assert_eq!(cpu.step_with_cop2(&mut bus, &mut gte), Step::Retired);
    assert_eq!(cpu.step_with_cop2(&mut bus, &mut gte), Step::Retired);
    cpu.set_external_irq(true);
    // A busy GTE declines it: nothing happens until the machine retries.
    assert_eq!(cpu.step_with_cop2(&mut bus, &mut gte), Step::Unsupported);
    assert_eq!(
        (cpu.pc(), cpu.cp0(13) & 0x7c, cpu.reg(3)),
        (ENTRY + 8, 0, 0)
    );
    gte.busy = false;
    assert_eq!(cpu.step_with_cop2(&mut bus, &mut gte), Step::Exception(0));
    assert_eq!(gte.commands, 1);
    assert_eq!(
        (cpu.cp0(14), cpu.pc(), cpu.reg(3)),
        (ENTRY + 8, 0x8000_0080, 0x4433_2211)
    );
    // Any other instruction at the interrupted PC waits for the return.
    let code = [cop(4, 1, 12), 0];
    let (mut cpu, mut bus) = boot(ENTRY, &code);
    cpu.set_reg(1, (1 << 30) | (1 << 10) | 1);
    assert_eq!(cpu.step_with_cop2(&mut bus, &mut gte), Step::Retired);
    cpu.set_external_irq(true);
    assert_eq!(cpu.step_with_cop2(&mut bus, &mut gte), Step::Exception(0));
    assert_eq!((gte.commands, cpu.cp0(14)), (1, ENTRY + 4));
}
