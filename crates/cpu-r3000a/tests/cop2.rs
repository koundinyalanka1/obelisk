mod support;

use core::cell::Cell;
use cpu_r3000a::{Bus, BusFault, Cop2, Cpu, Step, Width};
use support::Ram;

const TEXT: u32 = 0x40;
const DATA: usize = 0x100;
const CU2: u32 = 1 << 30;
const USER: u32 = 1 << 1;
const ISOLATE: u32 = 1 << 16;
const RE: u32 = 1 << 25;
const BD: u32 = 1 << 31;
const BT: u32 = 1 << 30;
const TAR: u8 = 6;
const BAD_VADDR: u8 = 8;
const STATUS: u8 = 12;
const CAUSE: u8 = 13;
const EPC: u8 = 14;

fn transfer(op: u32, rt: u32, rd: u32) -> u32 {
    0x4800_0000 | op << 21 | rt << 16 | rd << 11
}

fn memory(op: u32, base: u32, rt: u32, offset: i16) -> u32 {
    op << 26 | base << 21 | rt << 16 | u32::from(offset as u16)
}

// No console-specific register behavior. The call count is instrumentation,
// distinct from the unit state observable by the guest.
#[derive(Default)]
struct Unit {
    data: [u32; 32],
    control: [u32; 32],
    accepts: Option<u32>,
    executed: u32,
    calls: Cell<u32>,
}

impl Unit {
    fn called(&self) {
        self.calls.set(self.calls.get() + 1);
    }
}

impl Cop2 for Unit {
    fn read_data(&self, index: u8) -> u32 {
        self.called();
        self.data[usize::from(index)]
    }

    fn write_data(&mut self, index: u8, value: u32) {
        self.called();
        self.data[usize::from(index)] = value;
    }

    fn read_control(&self, index: u8) -> u32 {
        self.called();
        self.control[usize::from(index)]
    }

    fn write_control(&mut self, index: u8, value: u32) {
        self.called();
        self.control[usize::from(index)] = value;
    }

    fn command(&mut self, imm25: u32) -> bool {
        self.called();
        if self.accepts != Some(imm25) {
            return false;
        }
        self.executed += 1;
        true
    }
}

struct TestBus {
    ram: Ram,
    fetches: usize,
    accesses: usize,
    fault: Option<BusFault>,
}

impl TestBus {
    fn word_access(&mut self, width: Width) -> Result<(), BusFault> {
        assert_eq!(width, Width::Word);
        self.accesses += 1;
        self.fault.map_or(Ok(()), Err)
    }
}

impl Bus for TestBus {
    fn fetch32(&mut self, addr: u32) -> Result<u32, BusFault> {
        self.fetches += 1;
        self.ram.fetch32(addr)
    }

    fn read(&mut self, addr: u32, width: Width) -> Result<u32, BusFault> {
        self.word_access(width)?;
        self.ram.read(addr, width)
    }

    fn write(&mut self, addr: u32, width: Width, value: u32) -> Result<(), BusFault> {
        self.word_access(width)?;
        self.ram.write(addr, width, value)
    }

    fn write_masked32(&mut self, _: u32, _: u32, _: u8) -> Result<(), BusFault> {
        panic!("SWC2 must issue one full word write")
    }
}

struct Rig {
    cpu: Cpu,
    bus: TestBus,
    unit: Unit,
}

impl Rig {
    fn new(status: u32, program: &[u32]) -> Self {
        let mut ram = Ram::with_words(TEXT as usize - 12, &[0x4081_6000, 0, 0]); // MTC0 r1,SR
        ram.put_words(TEXT as usize, program);
        let mut rig = Self {
            cpu: Cpu::new(TEXT - 12),
            bus: TestBus {
                ram,
                accesses: 0,
                fetches: 0,
                fault: None,
            },
            unit: Unit::default(),
        };
        rig.cpu.set_reg(1, status);
        rig.retire(3);
        rig
    }

    fn step(&mut self) -> Step {
        self.cpu.step_with_cop2(&mut self.bus, &mut self.unit)
    }

    fn retire(&mut self, count: usize) {
        for _ in 0..count {
            let pc = self.cpu.pc();
            assert_eq!(self.step(), Step::Retired, "pc={pc:#010x}");
        }
    }
}

#[test]
fn all_data_and_control_selectors_have_independent_values_and_delayed_gpr_reads() {
    // Isolate-cache and user reverse-endian modes restrict data memory, not moves.
    for mode in [0, USER, ISOLATE, USER | RE] {
        for rd in 0..32 {
            let mut r = Rig::new(
                CU2 | mode,
                &[
                    transfer(4, 3, rd), // MTC2
                    transfer(6, 4, rd), // CTC2
                    0,
                    0,
                    transfer(0, 5, rd), // MFC2
                    0x00a0_3021,
                    0x00a0_3821,        // move r6/r7,r5
                    transfer(2, 5, rd), // CFC2
                    0x00a0_4021,
                    0x00a0_4821, // move r8/r9,r5
                ],
            );
            let data = 0x8765_0000 | rd;
            let control = 0xfedc_0000 | rd;
            r.cpu.set_reg(3, data);
            r.cpu.set_reg(4, control);
            r.cpu.set_reg(5, 7);
            r.retire(10);
            assert_eq!(
                (r.unit.data[rd as usize], r.unit.control[rd as usize]),
                (data, control)
            );
            assert_eq!((r.cpu.reg(6), r.cpu.reg(7)), (7, data));
            assert_eq!((r.cpu.reg(8), r.cpu.reg(9)), (data, control));
            assert_eq!((r.unit.calls.get(), r.bus.accesses), (4, 0));
        }
    }
}

#[test]
fn moves_sample_old_gprs_and_share_load_cancellation_and_wired_zero() {
    for to_unit in [4, 6] {
        let mut r = Rig::new(
            CU2,
            &[
                transfer(0, 5, 1),
                transfer(to_unit, 5, 3), // store reads old r5
                transfer(0, 5, 2),
                0x24a5_0001, // addiu r5,r5,1 cancels MFC2
                transfer(0, 5, 2),
                transfer(2, 5, 2), // CFC2 supersedes MFC2
                0x00a0_3021,
                0x00a0_3821, // move r6/r7,r5
                transfer(0, 0, 2),
                transfer(2, 0, 2),
                0,
                transfer(to_unit, 0, 31),
            ],
        );
        r.cpu.set_reg(5, 7);
        r.unit.data[1] = 0x10;
        r.unit.data[2] = 0x1111;
        r.unit.control[2] = 0x2222;
        r.unit.data[31] = u32::MAX;
        r.unit.control[31] = u32::MAX;
        r.retire(12);
        assert_eq!(
            (r.cpu.reg(0), r.cpu.reg(6), r.cpu.reg(7)),
            (0, 0x11, 0x2222)
        );
        let bank = if to_unit == 4 {
            r.unit.data
        } else {
            r.unit.control
        };
        assert_eq!((bank[3], bank[31]), (7, 0));
    }
}

#[test]
fn word_transfers_use_one_data_access_old_base_and_no_gpr_destination() {
    for mode in [0, USER, RE] {
        // RE has no effect in kernel mode.
        let mut r = Rig::new(
            CU2 | mode,
            &[
                transfer(0, 4, 1),
                memory(0x32, 4, 4, -4),
                0,
                0,
                memory(0x3a, 4, 4, 0x10c),
            ],
        );
        r.cpu.set_reg(4, DATA as u32 + 4);
        r.unit.data[1] = 0xffff_fff8;
        r.unit.control[4] = 0x0102_0304;
        r.bus
            .ram
            .put_words(DATA, &[0xdead_beef, 0xaaaa_aaaa, 0x1234_5678]);
        r.retire(2);
        assert_eq!(
            (r.cpu.reg(4), r.unit.data[4], r.bus.accesses),
            (0xffff_fff8, 0xdead_beef, 1)
        );
        r.retire(3);
        assert_eq!(r.bus.accesses, 2);
        assert_eq!(
            &r.bus.ram.bytes[DATA..DATA + 12],
            &[
                0xef, 0xbe, 0xad, 0xde, 0xef, 0xbe, 0xad, 0xde, 0x78, 0x56, 0x34, 0x12
            ]
        );
        assert_eq!(r.unit.control[4], 0x0102_0304);
    }
}

#[test]
fn cu2_and_unit_presence_gate_all_cop2_forms_before_access_or_decode() {
    for word in [
        transfer(0, 2, 3),
        transfer(2, 2, 3),
        transfer(4, 2, 3),
        transfer(6, 2, 3),
        0x4900_0003,
        0x4901_0003,
        0x4bff_ffff,
        transfer(1, 2, 3),
        memory(0x32, 3, 2, 0),
        memory(0x3a, 3, 2, 0),
    ] {
        for mode in [0, USER, ISOLATE, USER | ISOLATE] {
            for attached in [false, true] {
                let mut r = Rig::new(mode, &[word]);
                r.cpu.set_reg(3, 0x8000_0001);
                let step = if attached {
                    r.step()
                } else {
                    r.cpu.step(&mut r.bus)
                };
                assert_eq!(step, Step::Exception(11), "{word:08x}");
                assert_eq!(r.cpu.cp0(CAUSE), (2 << 28) | (11 << 2));
                assert_eq!((r.cpu.cp0(EPC), r.cpu.cp0(BAD_VADDR)), (TEXT, 0));
                assert_eq!((r.bus.accesses, r.unit.calls.get()), (0, 0));
            }
            let mut r = Rig::new(CU2 | mode, &[word]);
            r.cpu.set_reg(3, 0x8000_0001);
            assert_eq!(r.cpu.step(&mut r.bus), Step::Unsupported, "{word:08x}");
            assert_eq!((r.cpu.pc(), r.cpu.cp0(CAUSE), r.bus.accesses), (TEXT, 0, 0));
        }
    }
}

#[test]
fn address_errors_precede_unsupported_data_modes_and_both_precede_transfers() {
    for (op, code) in [(0x32, 4), (0x3a, 5)] {
        for (mode, addr, result) in [
            (0, DATA as u32 + 1, Step::Exception(code)),
            (USER, 0x8000_0000, Step::Exception(code)),
            (ISOLATE, DATA as u32 + 2, Step::Exception(code)),
            (USER | RE, 0xa000_0100, Step::Exception(code)),
            (ISOLATE, DATA as u32, Step::Unsupported),
            (ISOLATE | USER, DATA as u32, Step::Unsupported),
            (RE | USER, DATA as u32, Step::Unsupported),
        ] {
            let mut r = Rig::new(CU2 | mode, &[memory(op, 3, 2, 0)]);
            r.cpu.set_reg(3, addr);
            assert_eq!(r.step(), result, "op={op:#x} mode={mode:#x}");
            assert_eq!((r.bus.accesses, r.unit.calls.get()), (0, 0));
            if result == Step::Unsupported {
                assert_eq!(
                    (r.cpu.pc(), r.cpu.cp0(STATUS), r.cpu.cp0(CAUSE)),
                    (TEXT, CU2 | mode, 0)
                );
            } else {
                assert_eq!(
                    (r.cpu.cp0(EPC), r.cpu.cp0(BAD_VADDR), r.cpu.cp0(CAUSE)),
                    (TEXT, addr, u32::from(code) << 2)
                );
            }
        }
    }
}

#[test]
fn refused_and_faulting_bus_transfers_do_not_modify_the_destination() {
    for op in [0x32, 0x3a] {
        let mut r = Rig::new(CU2, &[transfer(0, 2, 1), memory(op, 3, 2, 0)]);
        r.cpu.set_reg(2, 9);
        r.cpu.set_reg(3, DATA as u32);
        r.unit.data[1] = 0xbeef_beef;
        r.unit.data[2] = 0x1234_5678;
        r.bus.ram.put_words(DATA, &[0xdead_dead]);
        r.retire(1);
        let before = r.bus.ram.bytes;
        r.bus.fault = Some(BusFault::Unsupported);
        assert_eq!(r.step(), Step::Unsupported);
        assert_eq!(
            (r.cpu.pc(), r.cpu.cp0(CAUSE), r.cpu.reg(2)),
            (TEXT + 4, 0, 9)
        );
        r.bus.fault = Some(BusFault::Unmapped);
        assert_eq!(r.step(), Step::Exception(7));
        assert_eq!(
            (r.cpu.cp0(EPC), r.cpu.cp0(CAUSE), r.cpu.reg(2)),
            (TEXT + 4, 7 << 2, 0xbeef_beef)
        );
        assert_eq!(r.bus.accesses, 2);
        assert_eq!(r.bus.ram.bytes, before);
        assert_eq!(r.unit.data[2], 0x1234_5678);
        if op == 0x32 {
            assert_eq!(r.unit.calls.get(), 1, "failed LWC2 wrote to COP2");
        }
    }
}

#[test]
fn commands_receive_exact_imm25_and_refusal_is_retryable_with_a_pending_load() {
    for imm25 in [0, 1, 0x0123_4567, 0x01ff_ffff] {
        let mut r = Rig::new(CU2 | USER, &[transfer(2, 5, 31), 0x4a00_0000 | imm25]);
        r.unit.control[31] = 0xf012_abcd;
        r.retire(1);
        assert_eq!(r.step(), Step::Unsupported);
        assert_eq!(
            (r.cpu.pc(), r.cpu.reg(5), r.cpu.cp0(CAUSE), r.unit.executed),
            (TEXT + 4, 0, 0, 0)
        );
        r.unit.accepts = Some(imm25);
        r.retire(1);
        assert_eq!(
            (r.cpu.pc(), r.cpu.reg(5), r.unit.executed),
            (TEXT + 8, 0xf012_abcd, 1)
        );
    }
}

#[test]
fn unknown_transfer_and_branch_encodings_do_not_invoke_the_unit() {
    for word in [transfer(1, 2, 0), transfer(6, 2, 5) | 1, 0x4902_0003] {
        let mut r = Rig::new(CU2, &[word]);
        assert_eq!(r.step(), Step::Unsupported, "{word:08x}");
        assert_eq!(
            (r.cpu.pc(), r.cpu.cp0(CAUSE), r.unit.calls.get()),
            (TEXT, 0, 0)
        );
    }
}

#[test]
fn bc2f_takes_and_bc2t_falls_through_after_the_same_delay_slot() {
    for (word, dest) in [(0x4900_fffe, TEXT - 4), (0x4901_fffe, TEXT + 8)] {
        let mut r = Rig::new(CU2, &[word, 0x2402_0007]); // slot: addiu r2,zero,7
        r.unit.control.fill(u32::MAX);
        r.cpu.set_reg(31, u32::MAX);
        r.retire(1);
        assert_eq!(r.cpu.pc(), TEXT + 4);
        r.retire(1);
        assert_eq!(
            (r.cpu.pc(), r.cpu.reg(2), r.cpu.reg(31)),
            (dest, 7, u32::MAX)
        );
        assert_eq!(r.unit.calls.get(), 0);
    }
}

#[test]
fn refusal_then_fault_in_a_cop2_branch_slot_keeps_epc_bd_bt_and_tar() {
    for (branch, flags, tar) in [
        (0x4900_0003, BD | BT, TEXT + 16),
        (0x4901_0003, BD, TEXT + 8),
    ] {
        let mut r = Rig::new(CU2, &[branch, memory(0x3a, 3, 2, 0)]);
        r.cpu.set_reg(3, DATA as u32);
        r.retire(1);
        r.bus.fault = Some(BusFault::Unsupported);
        assert_eq!(r.step(), Step::Unsupported);
        assert_eq!((r.cpu.pc(), r.cpu.cp0(CAUSE)), (TEXT + 4, 0));
        r.cpu.set_reg(3, DATA as u32 + 1);
        assert_eq!(r.step(), Step::Exception(5));
        assert_eq!(
            (r.cpu.cp0(EPC), r.cpu.cp0(TAR), r.cpu.cp0(CAUSE)),
            (TEXT, tar, flags | (5 << 2))
        );
        assert_eq!(r.cpu.cp0(BAD_VADDR), DATA as u32 + 1);
        assert_eq!(r.bus.accesses, 1);
    }
}

#[test]
fn irq_commits_a_cop2_load_before_the_next_fetch_or_transfer() {
    let mut r = Rig::new(CU2 | 0x401, &[transfer(2, 5, 31), memory(0x3a, 3, 2, 0)]);
    r.unit.control[31] = 0x8765_4321;
    r.cpu.set_reg(3, 1);
    r.retire(1);
    let fetched = r.bus.fetches;
    assert_eq!(r.cpu.reg(5), 0);
    r.cpu.set_external_irq(true);
    assert_eq!(r.step(), Step::Exception(0));
    assert_eq!(
        (r.cpu.cp0(EPC), r.cpu.cp0(CAUSE), r.cpu.reg(5)),
        (TEXT + 4, 1 << 10, 0x8765_4321)
    );
    // With CU2 set, interrupt entry reads the instruction at EPC to find a
    // GTE command it must execute first; an SWC2 is not one.
    assert_eq!(
        (r.bus.fetches, r.bus.accesses, r.unit.calls.get()),
        (fetched + 1, 0, 1)
    );
}
