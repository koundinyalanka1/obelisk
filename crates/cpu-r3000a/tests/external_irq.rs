mod support;

use cpu_r3000a::{Bus, BusFault, Cpu, Step, Width};
use support::Ram;

const TEXT: u32 = 0x40;
const VECTOR: u32 = 0x8000_0080;
const TAR: u8 = 6;
const STATUS: u8 = 12;
const CAUSE: u8 = 13;
const EPC: u8 = 14;
const IEC: u32 = 1;
const IM2: u32 = 1 << 10;
const IP2: u32 = 1 << 10;
const BT: u32 = 1 << 30;
const BD: u32 = 1 << 31;
const BEQ_R2_ZERO_PLUS_THREE: u32 = 0x1040_0003;
const INC_R3: u32 = 0x2463_0001;

fn mtc0(rt: u8, rd: u8) -> u32 {
    0x4080_0000 | (u32::from(rt) << 16) | (u32::from(rd) << 11)
}

fn machine(words: &[u32]) -> (Cpu, Ram) {
    (Cpu::new(TEXT), Ram::with_words(TEXT as usize, words))
}

fn retire(cpu: &mut Cpu, ram: &mut Ram, count: usize) {
    for _ in 0..count {
        let pc = cpu.pc();
        assert_eq!(cpu.step(ram), Step::Retired, "pc={pc:#010x}");
    }
}

struct NoBusAccess;

impl Bus for NoBusAccess {
    fn fetch32(&mut self, addr: u32) -> Result<u32, BusFault> {
        panic!("interrupt fetched {addr:#010x}")
    }

    fn read(&mut self, _: u32, _: Width) -> Result<u32, BusFault> {
        unreachable!()
    }

    fn write(&mut self, _: u32, _: Width, _: u32) -> Result<(), BusFault> {
        unreachable!()
    }

    fn write_masked32(&mut self, _: u32, _: u32, _: u8) -> Result<(), BusFault> {
        unreachable!()
    }
}

fn take_irq(cpu: &mut Cpu, epc: u32, flags: u32) {
    assert_eq!(cpu.step(&mut NoBusAccess), Step::Exception(0));
    assert_eq!(cpu.pc(), VECTOR);
    assert_eq!(cpu.cp0(EPC), epc);
    assert_eq!(cpu.cp0(CAUSE), IP2 | flags);
}

#[test]
fn ip2_is_sampled_only_with_both_iec_and_im2_enabled() {
    let enable = mtc0(1, STATUS);
    let words = [enable, mtc0(2, STATUS), INC_R3, enable, INC_R3];
    for masked in [IM2, IEC | 0x0300] {
        let (mut cpu, mut ram) = machine(&words);
        cpu.set_reg(1, IEC | IM2);
        cpu.set_reg(2, masked);
        retire(&mut cpu, &mut ram, 1);
        cpu.set_external_irq(true);
        cpu.set_external_irq(false);
        retire(&mut cpu, &mut ram, 1);
        assert_eq!(cpu.cp0(STATUS), masked);

        cpu.set_external_irq(true);
        assert_eq!(cpu.cp0(CAUSE), IP2);
        retire(&mut cpu, &mut ram, 2);
        assert_eq!(cpu.cp0(STATUS), IEC | IM2);
        take_irq(&mut cpu, TEXT + 16, 0);
        assert_eq!(cpu.reg(3), 1);
    }
}

#[test]
fn external_level_and_mtc0_control_disjoint_cause_bits() {
    const MFC2_R2_DATA0: u32 = 0x4802_0000;
    const SOFTWARE_IP: u32 = 0x0300;
    const EXCEPTION: u32 = BD | BT | (2 << 28) | (11 << 2);
    let (mut cpu, mut ram) = machine(&[mtc0(1, CAUSE), BEQ_R2_ZERO_PLUS_THREE, MFC2_R2_DATA0]);
    ram.put_words(0x80, &[mtc0(0, CAUSE)]);
    cpu.set_reg(1, u32::MAX);
    retire(&mut cpu, &mut ram, 2);
    assert_eq!(cpu.step(&mut ram), Step::Exception(11));
    assert_eq!(cpu.cp0(CAUSE), EXCEPTION | SOFTWARE_IP);
    for high in [true, true, false, false, true] {
        cpu.set_external_irq(high);
        let ip = if high { IP2 } else { 0 };
        assert_eq!(cpu.cp0(CAUSE), EXCEPTION | SOFTWARE_IP | ip);
    }
    retire(&mut cpu, &mut ram, 1);
    assert_eq!(cpu.cp0(CAUSE), EXCEPTION | IP2);
    cpu.set_external_irq(false);
    assert_eq!(cpu.cp0(CAUSE), EXCEPTION);
    assert_eq!(cpu.cp0(EPC), TEXT + 4);
    assert_eq!(cpu.cp0(TAR), TEXT + 20);
}

#[test]
fn irq_just_before_a_delay_slot_saves_branch_epc_bd_bt_and_tar() {
    for (r2, flags, tar) in [(0, BD | BT, TEXT + 20), (1, BD, TEXT + 12)] {
        let (mut cpu, mut ram) = machine(&[mtc0(1, STATUS), BEQ_R2_ZERO_PLUS_THREE, INC_R3]);
        cpu.set_reg(1, IEC | IM2);
        cpu.set_reg(2, r2);
        retire(&mut cpu, &mut ram, 2);
        assert_eq!(cpu.pc(), TEXT + 8);
        cpu.set_external_irq(true);
        take_irq(&mut cpu, TEXT + 4, flags);
        assert_eq!(cpu.cp0(TAR), tar);
        assert_eq!(cpu.reg(3), 0);
    }
}

#[test]
fn irq_entry_completes_the_pending_load() {
    const DATA: usize = 0x100;
    const LW_R2_AT_R4: u32 = 0x8c82_0000;
    let (mut cpu, mut ram) = machine(&[mtc0(1, STATUS), LW_R2_AT_R4, INC_R3]);
    ram.put_words(DATA, &[0x1234_5678]);
    cpu.set_reg(1, IEC | IM2);
    cpu.set_reg(4, DATA as u32);
    retire(&mut cpu, &mut ram, 2);
    cpu.set_external_irq(true);
    assert_eq!(cpu.reg(2), 0);
    take_irq(&mut cpu, TEXT + 8, 0);
    assert_eq!(cpu.reg(2), 0x1234_5678);
    assert_eq!(cpu.reg(3), 0);
}

#[test]
fn rfe_returns_to_epc_and_resamples_the_external_level() {
    const MFC0_R2_EPC: u32 = 0x4002_7000;
    const JR_R2: u32 = 0x0040_0008;
    const RFE: u32 = 0x4200_0010;
    let (mut cpu, mut ram) = machine(&[mtc0(1, STATUS), INC_R3]);
    ram.put_words(0x80, &[MFC0_R2_EPC, 0, JR_R2, RFE]);
    cpu.set_reg(1, IEC | IM2);
    retire(&mut cpu, &mut ram, 1);
    cpu.set_external_irq(true);
    take_irq(&mut cpu, TEXT + 4, 0);
    assert_eq!(cpu.cp0(STATUS), IM2 | (IEC << 2));
    retire(&mut cpu, &mut ram, 4);
    assert_eq!(cpu.pc(), TEXT + 4);
    assert_eq!(cpu.cp0(STATUS), IM2 | IEC);
    take_irq(&mut cpu, TEXT + 4, 0);
    cpu.set_external_irq(false);
    retire(&mut cpu, &mut ram, 4);
    assert_eq!(cpu.pc(), TEXT + 4);
    retire(&mut cpu, &mut ram, 1);
    assert_eq!(cpu.reg(3), 1);
}

#[test]
fn reset_starts_with_external_ip_low() {
    let (mut cpu, mut ram) = machine(&[mtc0(1, STATUS), INC_R3]);
    cpu.set_external_irq(true);
    assert_eq!(cpu.cp0(CAUSE), IP2);
    cpu = Cpu::new(TEXT);
    assert_eq!(cpu.cp0(CAUSE), 0);
    cpu.set_reg(1, IEC | IM2);
    retire(&mut cpu, &mut ram, 2);
    assert_eq!(cpu.reg(3), 1);
}
