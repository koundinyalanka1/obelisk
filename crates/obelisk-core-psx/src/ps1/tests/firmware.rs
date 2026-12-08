//! Firmware boot with synthetic ROMs: reset vector, BEV exceptions,
//! memory control, reset replay and refused accesses.

use super::File;
use crate::ps1::{Access, BIOS_SIZE, Firmware, FirmwareError, Halt, Machine};
use cpu_r3000a::{Bus, Width::Word};

const fn i(op: u32, rs: u32, rt: u32, imm: u16) -> u32 {
    (op << 26) | (rs << 21) | (rt << 16) | imm as u32
}

const AT: u32 = 1;
const T0: u32 = 8;
const T1: u32 = 9;
const T2: u32 = 10;
const K0: u32 = 26;
const K1: u32 = 27;

fn rom(code: &[(usize, &[u32])]) -> File {
    let mut file = File {
        bytes: vec![0; BIOS_SIZE],
        len: BIOS_SIZE as u64,
        reads: Vec::new(),
    };
    for &(at, words) in code {
        for (k, &word) in words.iter().enumerate() {
            file.put(at + 4 * k, word);
        }
    }
    file
}

/// Sets the BIOS delay register and DRAM_CTRL as a real BIOS does first,
/// takes a SYSCALL through the BEV vector, which returns past it, then
/// writes a RAM signature and spins.
fn syscall_rom() -> File {
    rom(&[
        (
            0,
            &[
                i(0x0f, 0, T0, 0x0013),
                i(0x0d, T0, T0, 0x243f),
                i(0x0f, 0, AT, 0x1f80),
                i(0x2b, AT, T0, 0x1010),
                i(0x0d, 0, T0, 0x0b88),
                i(0x2b, AT, T0, 0x1060),
                0x0000_000c,
                i(0x0f, 0, T1, 0xa000),
                i(0x0f, 0, T2, 0x600d),
                i(0x0d, T2, T2, 0xf00d),
                i(0x2b, T1, T2, 0x0100),
                i(0x04, 0, 0, 0xffff),
                0,
            ],
        ),
        (
            0x180,
            &[
                (0x10 << 26) | (K0 << 16) | (14 << 11),
                (0x10 << 26) | (K1 << 16) | (13 << 11),
                i(0x09, K0, K0, 4),
                K0 << 21 | 0x08,
                0x4200_0010,
            ],
        ),
    ])
}

#[test]
fn firmware_reads_in_bounded_chunks_and_needs_exactly_512_kib() {
    let mut file = syscall_rom();
    let firmware = Firmware::read(&mut file).unwrap();
    assert_eq!(file.reads.len(), 8);
    assert!(file.reads.iter().all(|&(_, len)| len == 64 * 1024));
    assert_eq!(firmware.sha1(), emu_common::sha1(&file.bytes));
    assert_eq!(firmware.known(), None);
    for len in [0, BIOS_SIZE - 1, BIOS_SIZE + 1] {
        let mut file = File {
            bytes: vec![0; len],
            len: len as u64,
            reads: Vec::new(),
        };
        assert_eq!(Firmware::read(&mut file).err(), Some(FirmwareError::Size));
        assert!(file.reads.is_empty());
    }
    let mut short = syscall_rom();
    short.bytes.truncate(BIOS_SIZE - 1);
    assert!(matches!(
        Firmware::read(&mut short),
        Err(FirmwareError::Media(_))
    ));
}

#[test]
fn the_reset_vector_runs_firmware_whose_exceptions_return_to_it() {
    let mut machine = Machine::boot(Firmware::read(&mut syscall_rom()).unwrap()).unwrap();
    for _ in 0..2 {
        assert_eq!(machine.run_frame(), None);
        assert_eq!(machine.cpu.reg(K1 as u8) & 0x7c, 8 << 2);
        assert_eq!(machine.cpu.reg(K0 as u8), 0xbfc0_001c);
        assert_eq!(machine.ram()[0x100..0x104], 0x600d_f00du32.to_le_bytes());
        // Spinning on the branch or in its delay slot.
        assert!(matches!(machine.cpu.pc(), 0xbfc0_002c | 0xbfc0_0030));
        assert_eq!(machine.cpu.cp0(12), 1 << 22);
        assert_eq!(machine.bus.read(0x1f80_1010, Word), Ok(0x0013_243f));
        machine.reset();
        assert_eq!(machine.ram()[0x100..0x104], [0; 4]);
        assert_eq!(machine.cpu.pc(), 0xbfc0_0000);
    }
}

#[test]
fn firmware_delivers_every_exception_but_halts_on_a_refused_access() {
    // BREAK goes to the handler at 0xbfc00180, which reads the unimplemented CD controller.
    let mut file = rom(&[
        (0, &[0x0000_000d]),
        (0x180, &[i(0x0f, 0, AT, 0x1f80), i(0x25, AT, T0, 0x1800), 0]),
    ]);
    let mut machine = Machine::boot(Firmware::read(&mut file).unwrap()).unwrap();
    let halt = Some(Halt::Unsupported {
        pc: 0xbfc0_0184,
        access: Some(Access::Read {
            addr: 0x1f80_1800,
            bytes: 2,
        }),
    });
    assert_eq!(machine.run_frame(), halt);
    assert_eq!(machine.cpu.cp0(13) & 0x7c, 9 << 2);
    assert_eq!(machine.halt(), halt);
    machine.reset();
    assert_eq!(machine.run_frame(), halt);
}
