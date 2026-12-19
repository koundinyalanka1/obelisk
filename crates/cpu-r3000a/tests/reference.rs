mod support;

use cpu_r3000a::{Bus, BusFault, Cpu, Step, Width};
use support::Ram;

const TEXT: u32 = 0x40;
const DATA: usize = 0x100;
const NOP: u32 = 0;
const SYSCALL: u32 = 0x0000_000c;
const BREAK: u32 = 0x0000_000d;
const LW_R2_AT_R1: u32 = 0x8c22_0000;
const LWL_R2_AT_R1: u32 = 0x8822_0000;
const LWR_R2_AT_R1: u32 = 0x9822_0000;
const SW_R2_AT_R1: u32 = 0xac22_0000;
const BEQ_R1_R2_PLUS_TWO: u32 = 0x1022_0002;
const MOVE_R3_R2: u32 = 0x0040_1821;
const MOVE_R4_R2: u32 = 0x0040_2021;
const STATUS: u8 = 12;
const CAUSE: u8 = 13;
const EPC: u8 = 14;
const BAD_VADDR: u8 = 8;
const BEV: u32 = 1 << 22;

fn machine(words: &[u32]) -> (Cpu, Ram) {
    (Cpu::new(TEXT), Ram::with_words(TEXT as usize, words))
}

fn retire(cpu: &mut Cpu, bus: &mut impl Bus, count: usize) {
    for _ in 0..count {
        let pc = cpu.pc();
        match cpu.step(bus) {
            Step::Retired => {}
            Step::Exception(code) => panic!("exception {code} at {pc:#010x}, expected retirement"),
            Step::Unsupported => panic!("unsupported step at {pc:#010x}, expected retirement"),
        }
    }
}

fn exception(cpu: &mut Cpu, bus: &mut impl Bus, code: u8, epc: u32, delay_slot: bool) {
    let pc = cpu.pc();
    let vector = if cpu.cp0(STATUS) & BEV == 0 {
        0x8000_0080
    } else {
        0xbfc0_0180
    };
    match cpu.step(bus) {
        Step::Exception(actual) => assert_eq!(actual, code, "exception at {pc:#010x}"),
        Step::Retired => panic!("retired at {pc:#010x}, expected exception {code}"),
        Step::Unsupported => panic!("unsupported step at {pc:#010x}, expected exception {code}"),
    }
    assert_eq!(cpu.pc(), vector, "exception vector");
    assert_eq!(cpu.cp0(EPC), epc, "EPC");
    assert_eq!((cpu.cp0(CAUSE) >> 2) & 31, u32::from(code), "Cause.ExcCode");
    assert_eq!(cpu.cp0(CAUSE) >> 31 != 0, delay_slot, "Cause.BD");
}

#[test]
fn integer_alu_vectors() {
    for (name, word, r1, r2, expected_r3) in [
        ("add", 0x0022_1820, 0x8000_0000, 1, 0x8000_0001),
        ("addu", 0x0022_1821, 0xffff_ffff, 1, 0),
        ("sub", 0x0022_1822, 0, 1, 0xffff_ffff),
        ("subu", 0x0022_1823, 0x8000_0000, 1, 0x7fff_ffff),
        ("and", 0x0022_1824, 0xaa00_ff00, 0x0f0f_0f0f, 0x0a00_0f00),
        ("or", 0x0022_1825, 0xaa00_ff00, 0x0f0f_0f0f, 0xaf0f_ff0f),
        ("xor", 0x0022_1826, 0xaa00_ff00, 0x0f0f_0f0f, 0xa50f_f00f),
        ("nor", 0x0022_1827, 0xaa00_ff00, 0x0f0f_0f0f, 0x50f0_00f0),
        ("slt", 0x0022_182a, 0x8000_0000, 0x7fff_ffff, 1),
        ("sltu", 0x0022_182b, 0x8000_0000, 0x7fff_ffff, 0),
        ("sll", 0x0002_1fc0, 0, 3, 0x8000_0000),
        ("srl", 0x0002_1902, 0, 0x8000_0081, 0x0800_0008),
        ("sra", 0x0002_1903, 0, 0x8000_0081, 0xf800_0008),
        ("sllv", 0x0022_1804, 33, 0x8000_0001, 2),
        ("srlv", 0x0022_1806, 36, 0xf000_0000, 0x0f00_0000),
        ("srav", 0x0022_1807, 63, 0x8000_0000, 0xffff_ffff),
        ("addi", 0x2023_fffe, 1, 0, 0xffff_ffff),
        ("addiu", 0x2423_ffff, 0x8000_0000, 0, 0x7fff_ffff),
        ("slti", 0x2823_ffff, 0, 0, 0),
        ("sltiu", 0x2c23_ffff, 0x0001_0000, 0, 1),
        ("andi", 0x3023_8001, 0xffff_ffff, 0, 0x0000_8001),
        ("ori", 0x3423_8001, 0x1234_0000, 0, 0x1234_8001),
        ("xori", 0x3823_8001, 0xffff_0001, 0, 0xffff_8000),
        ("lui", 0x3c03_8001, 0, 0, 0x8001_0000),
    ] {
        let (mut cpu, mut bus) = machine(&[word]);
        cpu.set_reg(1, r1);
        cpu.set_reg(2, r2);
        cpu.set_reg(3, 0x1357_9bdf);
        retire(&mut cpu, &mut bus, 1);
        assert_eq!(cpu.reg(3), expected_r3, "{name}, encoding {word:#010x}");
        assert_eq!(cpu.pc(), TEXT + 4, "{name}");
    }
}

#[test]
fn signed_overflow_traps_without_writing_the_destination() {
    for (word, r1, r2) in [
        (0x0022_1820, 0x7fff_ffff, 1),
        (0x0022_1820, 0x8000_0000, 0xffff_ffff),
        (0x0022_1822, 0x7fff_ffff, 0xffff_ffff),
        (0x0022_1822, 0x8000_0000, 1),
        (0x2023_0001, 0x7fff_ffff, 0),
        (0x2023_ffff, 0x8000_0000, 0),
        (0x0022_0020, 0x7fff_ffff, 1),
    ] {
        let (mut cpu, mut bus) = machine(&[word]);
        cpu.set_reg(1, r1);
        cpu.set_reg(2, r2);
        cpu.set_reg(3, 0x4455_6677);
        exception(&mut cpu, &mut bus, 12, TEXT, false);
        assert_eq!(cpu.reg(3), 0x4455_6677, "encoding {word:#010x}");
        assert_eq!(cpu.reg(0), 0);
    }
}

#[test]
fn multiply_and_divide_hi_lo_vectors() {
    const MULT: u32 = 0x0022_0018;
    const MULTU: u32 = 0x0022_0019;
    const DIV: u32 = 0x0022_001a;
    const DIVU: u32 = 0x0022_001b;
    const MFHI_R3: u32 = 0x0000_1810;
    const MFLO_R4: u32 = 0x0000_2012;
    for (word, r1, r2, hi, lo) in [
        (MULT, 0xffff_fff9, 3, 0xffff_ffff, 0xffff_ffeb),
        (MULT, 0x8000_0000, 2, 0xffff_ffff, 0),
        (MULTU, 0x8000_0000, 2, 1, 0),
        (MULTU, 0x0001_0001, 0xffff_ffff, 0x0001_0000, 0xfffe_ffff),
        (DIV, 0xffff_fff9, 3, 0xffff_ffff, 0xffff_fffe),
        (DIV, 7, 0xffff_fffd, 1, 0xffff_fffe),
        (DIV, 7, 0, 7, 0xffff_ffff),
        (DIV, 0, 0, 0, 0xffff_ffff),
        (DIV, 0xffff_fff9, 0, 0xffff_fff9, 1),
        (DIV, 0x8000_0000, 0xffff_ffff, 0, 0x8000_0000),
        (DIVU, 0xffff_ffff, 2, 1, 0x7fff_ffff),
        (DIVU, 0x8000_0000, 0, 0x8000_0000, 0xffff_ffff),
    ] {
        let (mut cpu, mut bus) = machine(&[word, MFHI_R3, MFLO_R4]);
        cpu.set_reg(1, r1);
        cpu.set_reg(2, r2);
        retire(&mut cpu, &mut bus, 3);
        assert_eq!((cpu.hi(), cpu.lo()), (hi, lo), "{word:#010x} {r1} {r2}");
        assert_eq!((cpu.reg(3), cpu.reg(4)), (hi, lo));
    }
}

#[test]
fn mthi_mtlo_and_wired_zero() {
    let (mut cpu, mut bus) = machine(&[0x0020_0011, 0x0040_0013, 0x2400_ffff, 0x2403_0001]);
    cpu.set_reg(1, 0x1122_3344);
    cpu.set_reg(2, 0xaabb_ccdd);
    retire(&mut cpu, &mut bus, 4);
    assert_eq!((cpu.hi(), cpu.lo()), (0x1122_3344, 0xaabb_ccdd));
    assert_eq!((cpu.reg(0), cpu.reg(3)), (0, 1));
}

#[test]
fn little_endian_loads_extend_and_have_one_use_delay() {
    for (name, word, expected) in [
        ("lb", 0x8022_ffff, 0xffff_ff80),
        ("lbu", 0x9022_fffc, 0x0000_00e4),
        ("lh", 0x8422_fffe, 0xffff_8023),
        ("lh positive", 0x8422_fffc, 0x0000_71e4),
        ("lhu", 0x9422_fffe, 0x0000_8023),
        ("lw", 0x8c22_fffc, 0x8023_71e4),
    ] {
        let (mut cpu, mut bus) = machine(&[word, MOVE_R3_R2, MOVE_R4_R2]);
        bus.bytes[DATA..DATA + 4].copy_from_slice(&[0xe4, 0x71, 0x23, 0x80]);
        cpu.set_reg(1, (DATA + 4) as u32);
        cpu.set_reg(2, 0x7654_3210);
        retire(&mut cpu, &mut bus, 1);
        assert_eq!(cpu.reg(2), 0x7654_3210, "{name} issued");
        retire(&mut cpu, &mut bus, 2);
        assert_eq!(cpu.reg(3), 0x7654_3210, "{name} use in delay slot");
        assert_eq!((cpu.reg(2), cpu.reg(4)), (expected, expected), "{name}");
    }
}

#[test]
fn immediate_alu_overwrite_wins_over_pending_load() {
    let (mut cpu, mut bus) = machine(&[LW_R2_AT_R1, 0x2442_0001, MOVE_R3_R2]);
    bus.put_words(DATA, &[0x7654_3210]);
    cpu.set_reg(1, DATA as u32);
    cpu.set_reg(2, 17);
    retire(&mut cpu, &mut bus, 3);
    assert_eq!((cpu.reg(2), cpu.reg(3)), (18, 18));
}

#[test]
fn byte_halfword_and_word_stores_touch_only_their_addressed_bytes() {
    for (word, bytes) in [
        (0xa022_0001, [0xde, 0xef, 0xbe, 0xef]),
        (0xa422_0002, [0xde, 0xad, 0xef, 0xcd]),
        (SW_R2_AT_R1, [0xef, 0xcd, 0xab, 0x89]),
    ] {
        let (mut cpu, mut bus) = machine(&[word]);
        bus.bytes[DATA..DATA + 4].copy_from_slice(&[0xde, 0xad, 0xbe, 0xef]);
        cpu.set_reg(1, DATA as u32);
        cpu.set_reg(2, 0x89ab_cdef);
        retire(&mut cpu, &mut bus, 1);
        assert_eq!(&bus.bytes[DATA..DATA + 4], &bytes, "encoding {word:#010x}");
    }
}

#[test]
fn individual_lwl_and_lwr_preserve_unselected_register_bytes() {
    for (word, expected) in [
        (LWL_R2_AT_R1, 0x10bb_ccdd),
        (LWL_R2_AT_R1 | 1, 0x2110_ccdd),
        (LWL_R2_AT_R1 | 2, 0x3221_10dd),
        (LWL_R2_AT_R1 | 3, 0x4332_2110),
        (LWR_R2_AT_R1, 0x4332_2110),
        (LWR_R2_AT_R1 | 1, 0xaa43_3221),
        (LWR_R2_AT_R1 | 2, 0xaabb_4332),
        (LWR_R2_AT_R1 | 3, 0xaabb_cc43),
    ] {
        let (mut cpu, mut bus) = machine(&[word, MOVE_R3_R2, MOVE_R4_R2]);
        bus.bytes[DATA..DATA + 4].copy_from_slice(&[0x10, 0x21, 0x32, 0x43]);
        cpu.set_reg(1, DATA as u32);
        cpu.set_reg(2, 0xaabb_ccdd);
        retire(&mut cpu, &mut bus, 3);
        assert_eq!(cpu.reg(3), 0xaabb_ccdd, "load delay, encoding {word:#010x}");
        assert_eq!((cpu.reg(2), cpu.reg(4)), (expected, expected));
    }
}

#[test]
fn adjacent_lwl_lwr_merge_across_two_words_in_either_order() {
    let left = LWL_R2_AT_R1 | 3;
    let right = LWR_R2_AT_R1;
    for (first, second) in [(left, right), (right, left)] {
        let (mut cpu, mut bus) = machine(&[first, second, NOP, MOVE_R3_R2]);
        let bytes = [0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88];
        bus.bytes[DATA..DATA + 8].copy_from_slice(&bytes);
        cpu.set_reg(1, (DATA + 1) as u32);
        cpu.set_reg(2, 0xaabb_ccdd);
        retire(&mut cpu, &mut bus, 4);
        assert_eq!((cpu.reg(2), cpu.reg(3)), (0x5544_3322, 0x5544_3322));
    }
}

struct WriteOnlyPort {
    ram: Ram,
    reads: usize,
    transaction: Option<(u32, u8)>,
}

impl WriteOnlyPort {
    fn new(ram: Ram) -> Self {
        Self {
            ram,
            reads: 0,
            transaction: None,
        }
    }
}

impl Bus for WriteOnlyPort {
    fn fetch32(&mut self, addr: u32) -> Result<u32, BusFault> {
        self.ram.fetch32(addr)
    }

    fn read(&mut self, _: u32, _: Width) -> Result<u32, BusFault> {
        self.reads += 1;
        Err(BusFault::Unsupported)
    }

    fn write(&mut self, addr: u32, width: Width, value: u32) -> Result<(), BusFault> {
        match width {
            Width::Word => self.write_masked32(addr, value, 0b1111),
            _ => Err(BusFault::Unsupported),
        }
    }

    fn write_masked32(&mut self, addr: u32, value: u32, lanes: u8) -> Result<(), BusFault> {
        assert!(
            self.transaction.replace((addr, lanes)).is_none(),
            "split store"
        );
        self.ram.write_masked32(addr, value, lanes)
    }
}

#[test]
fn swl_swr_select_one_write_only_transaction_at_each_offset() {
    const SWL: u32 = 0xa822_0000;
    const SWR: u32 = 0xb822_0000;
    for (word, lanes, bytes) in [
        (SWL, 0b0001, [0x12, 0xb1, 0xc2, 0xd3]),
        (SWL | 1, 0b0011, [0x34, 0x12, 0xc2, 0xd3]),
        (SWL | 2, 0b0111, [0x56, 0x34, 0x12, 0xd3]),
        (SWL | 3, 0b1111, [0x78, 0x56, 0x34, 0x12]),
        (SWR, 0b1111, [0x78, 0x56, 0x34, 0x12]),
        (SWR | 1, 0b1110, [0xa0, 0x78, 0x56, 0x34]),
        (SWR | 2, 0b1100, [0xa0, 0xb1, 0x78, 0x56]),
        (SWR | 3, 0b1000, [0xa0, 0xb1, 0xc2, 0x78]),
    ] {
        let (mut cpu, mut ram) = machine(&[word]);
        ram.bytes[DATA..DATA + 4].copy_from_slice(&[0xa0, 0xb1, 0xc2, 0xd3]);
        let mut port = WriteOnlyPort::new(ram);
        cpu.set_reg(1, DATA as u32);
        cpu.set_reg(2, 0x1234_5678);
        retire(&mut cpu, &mut port, 1);
        assert_eq!(port.reads, 0, "unexpected read before store {word:#010x}");
        assert_eq!(port.transaction, Some((DATA as u32, lanes)));
        assert_eq!(
            &port.ram.bytes[DATA..DATA + 4],
            &bytes,
            "encoding {word:#010x}"
        );
    }
}

#[test]
fn taken_and_untaken_branches_execute_the_same_delay_slot() {
    for (r2, next, marker) in [(7, TEXT + 12, 0x33), (8, TEXT + 8, 0x22)] {
        let words = [BEQ_R1_R2_PLUS_TWO, 0x2403_0011, 0x2404_0022, 0x2404_0033];
        let (mut cpu, mut bus) = machine(&words);
        cpu.set_reg(1, 7);
        cpu.set_reg(2, r2);
        retire(&mut cpu, &mut bus, 1);
        assert_eq!(cpu.pc(), TEXT + 4);
        retire(&mut cpu, &mut bus, 1);
        assert_eq!((cpu.reg(3), cpu.pc()), (0x11, next));
        retire(&mut cpu, &mut bus, 1);
        assert_eq!(cpu.reg(4), marker);
    }
}

#[test]
fn signed_branch_conditions_and_negative_pc_relative_displacements() {
    for (name, word, r1, next) in [
        ("bltz", 0x0420_fffe, 0xffff_ffff, TEXT - 4),
        ("bltz", 0x0420_fffe, 0, TEXT + 8),
        ("bgez", 0x0421_fffe, 0, TEXT - 4),
        ("bgez", 0x0421_fffe, 0x8000_0000, TEXT + 8),
        ("blez", 0x1820_fffe, 0, TEXT - 4),
        ("blez", 0x1820_fffe, 0x7fff_ffff, TEXT + 8),
        ("bgtz", 0x1c20_fffe, 0x7fff_ffff, TEXT - 4),
        ("bgtz", 0x1c20_fffe, 0, TEXT + 8),
    ] {
        let (mut cpu, mut bus) = machine(&[word, 0x2403_0011]);
        cpu.set_reg(1, r1);
        retire(&mut cpu, &mut bus, 2);
        assert_eq!((cpu.reg(3), cpu.pc()), (0x11, next), "{name} {r1:#010x}");
    }
}

#[test]
fn slot_exception_has_branch_epc_and_bd_even_when_branch_is_not_taken() {
    for (r2, next) in [(7, TEXT + 12), (8, TEXT + 8)] {
        let (mut cpu, mut bus) = machine(&[BEQ_R1_R2_PLUS_TWO, SYSCALL, NOP, NOP]);
        cpu.set_reg(1, 7);
        cpu.set_reg(2, r2);
        retire(&mut cpu, &mut bus, 1);
        exception(&mut cpu, &mut bus, 8, TEXT, true);

        let (mut cpu, mut bus) = machine(&[BEQ_R1_R2_PLUS_TWO, NOP, BREAK, BREAK]);
        cpu.set_reg(1, 7);
        cpu.set_reg(2, r2);
        retire(&mut cpu, &mut bus, 2);
        exception(&mut cpu, &mut bus, 9, next, false);
    }
}

#[test]
fn jal_and_jalr_link_to_pc_plus_eight_before_the_slot_then_jr_returns() {
    let start = 0xa000_0000 | TEXT;
    for (call, link, copy_link_to_r4, return_jump) in [
        (0x0c00_0014, 31, 0x03e0_2021, 0x03e0_0008),
        (0x0020_3809, 7, 0x00e0_2021, 0x00e0_0008),
    ] {
        let words = [
            call,
            copy_link_to_r4,
            0x2405_0022,
            NOP,
            return_jump,
            0x2406_0033,
        ];
        let mut bus = Ram::with_words(TEXT as usize, &words);
        let mut cpu = Cpu::new(start);
        cpu.set_reg(1, start + 16);
        retire(&mut cpu, &mut bus, 2);
        assert_eq!((cpu.reg(link), cpu.reg(4)), (start + 8, start + 8));
        assert_eq!(cpu.pc(), start + 16);
        retire(&mut cpu, &mut bus, 2);
        assert_eq!((cpu.pc(), cpu.reg(6)), (start + 8, 0x33));
        retire(&mut cpu, &mut bus, 1);
        assert_eq!(cpu.reg(5), 0x22);
    }
}

#[test]
fn regimm_link_is_written_on_both_branch_outcomes() {
    for (word, r1, next) in [
        (0x0430_0002, 0xffff_ffff, TEXT + 12),
        (0x0430_0002, 0, TEXT + 8),
        (0x0431_0002, 0, TEXT + 12),
        (0x0431_0002, 0xffff_ffff, TEXT + 8),
    ] {
        let (mut cpu, mut bus) = machine(&[word, 0x03e0_2021, NOP, NOP]);
        cpu.set_reg(1, r1);
        retire(&mut cpu, &mut bus, 2);
        assert_eq!((cpu.reg(31), cpu.reg(4)), (TEXT + 8, TEXT + 8));
        assert_eq!(cpu.pc(), next);
    }
}

#[test]
fn exception_pushes_status_and_handler_returns_with_delayed_mfc0_and_rfe() {
    const MTC0_R2_STATUS: u32 = 0x4082_6000;
    const MFC0_R2_EPC: u32 = 0x4002_7000;
    const JR_R2: u32 = 0x0040_0008;
    const RFE: u32 = 0x4200_0010;
    for bev in [0, BEV] {
        let (mut cpu, mut bus) = machine(&[MTC0_R2_STATUS, NOP, SYSCALL, 0x2404_005a]);
        bus.put_words(0x80, &[MFC0_R2_EPC, MOVE_R3_R2, 0x2442_0004, JR_R2, RFE]);
        cpu.set_reg(2, bev | 0x19);
        retire(&mut cpu, &mut bus, 2);
        assert_eq!(cpu.cp0(STATUS) & (BEV | 0x3f), bev | 0x19);
        exception(&mut cpu, &mut bus, 8, TEXT + 8, false);
        assert_eq!(cpu.cp0(STATUS) & (BEV | 0x3f), bev | 0x24);
        if bev == 0 {
            retire(&mut cpu, &mut bus, 5);
            assert_eq!(cpu.reg(3), 0x19, "consumer in MFC0 load delay");
            assert_eq!(cpu.cp0(STATUS) & 0x3f, 0x29, "RFE pops IE/KU");
            assert_eq!(cpu.pc(), TEXT + 12);
            retire(&mut cpu, &mut bus, 1);
            assert_eq!(cpu.reg(4), 0x5a);
        }
    }
}

#[test]
fn disabled_coprocessor_exception_identifies_the_coprocessor() {
    const MTC0_ZERO_STATUS: u32 = 0x4080_6000;
    for (move_from, coprocessor) in [(0x4402_0000, 1), (0x4802_0000, 2)] {
        let (mut cpu, mut bus) = machine(&[MTC0_ZERO_STATUS, NOP, move_from]);
        cpu.set_reg(2, 0xabcd_1234);
        retire(&mut cpu, &mut bus, 2);
        exception(&mut cpu, &mut bus, 11, TEXT + 8, false);
        assert_eq!((cpu.cp0(CAUSE) >> 28) & 3, coprocessor, "Cause.CE");
        assert_eq!(cpu.reg(2), 0xabcd_1234);
    }
}

#[test]
fn load_before_a_faulting_instruction_still_writes_back() {
    let (mut cpu, mut bus) = machine(&[LW_R2_AT_R1, SYSCALL]);
    cpu.set_reg(1, DATA as u32);
    cpu.set_reg(2, 42);
    bus.put_words(DATA, &[0x1357_2468]);
    retire(&mut cpu, &mut bus, 1);
    exception(&mut cpu, &mut bus, 8, TEXT + 4, false);
    assert_eq!(cpu.reg(2), 0x1357_2468);
}

#[test]
fn misaligned_data_and_fetch_report_bad_vaddr_without_memory_side_effects() {
    for (word, addr, code) in [
        (LW_R2_AT_R1, DATA + 2, 4),
        (0x8c20_0000, DATA + 1, 4),
        (0x8422_0000, DATA + 1, 4),
        (SW_R2_AT_R1, DATA + 1, 5),
        (0xa422_0000, DATA + 3, 5),
    ] {
        let (mut cpu, mut bus) = machine(&[word]);
        cpu.set_reg(1, addr as u32);
        cpu.set_reg(2, 0x1357_9bdf);
        bus.bytes[DATA..DATA + 8].fill(0xac);
        exception(&mut cpu, &mut bus, code, TEXT, false);
        assert_eq!(cpu.cp0(BAD_VADDR), addr as u32);
        assert_eq!(cpu.reg(2), 0x1357_9bdf);
        assert_eq!(&bus.bytes[DATA..DATA + 8], &[0xac; 8]);
    }
    let mut cpu = Cpu::new(TEXT + 1);
    let mut bus = Ram::with_words(TEXT as usize, &[NOP, NOP]);
    exception(&mut cpu, &mut bus, 4, TEXT + 1, false);
    assert_eq!(cpu.cp0(BAD_VADDR), TEXT + 1);
}

#[test]
fn unmapped_instruction_and_data_bus_faults_are_distinct_from_unsupported_io() {
    let unmapped = 0x0010_0000;
    let mut cpu = Cpu::new(unmapped);
    let mut bus = Ram::with_words(0, &[]);
    exception(&mut cpu, &mut bus, 6, unmapped, false);

    for word in [LW_R2_AT_R1, SW_R2_AT_R1] {
        let (mut cpu, mut bus) = machine(&[word]);
        cpu.set_reg(1, unmapped);
        exception(&mut cpu, &mut bus, 7, TEXT, false);
    }
    let (mut cpu, ram) = machine(&[LW_R2_AT_R1]);
    cpu.set_reg(1, DATA as u32);
    let mut port = WriteOnlyPort::new(ram);
    assert!(matches!(cpu.step(&mut port), Step::Unsupported));
}

#[test]
fn guest_store_changes_a_previously_fetched_uncached_instruction() {
    const OLD: u32 = 0x2403_0001;
    const NEW: u32 = 0x2403_0042;
    const JR_R1: u32 = 0x0020_0008;
    let site = 0xa000_0000 | TEXT;
    let mut cpu = Cpu::new(site);
    let mut bus = Ram::with_words(TEXT as usize, &[OLD, SW_R2_AT_R1, JR_R1, NOP]);
    cpu.set_reg(1, site);
    cpu.set_reg(2, NEW);
    retire(&mut cpu, &mut bus, 1);
    assert_eq!(cpu.reg(3), 1);
    retire(&mut cpu, &mut bus, 3);
    assert_eq!(cpu.pc(), site);
    assert_eq!(&bus.bytes[TEXT as usize..][..4], &NEW.to_le_bytes());
    retire(&mut cpu, &mut bus, 1);
    assert_eq!(cpu.reg(3), 0x42);
}
