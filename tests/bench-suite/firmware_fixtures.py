"""Tiny BEV exception/return programs for the firmware-only C probe."""
from pathlib import Path
import struct


def rom(signature):
    image = bytearray(512 * 1024)
    # syscall; ori t0,zero,signature; sw t0,0x100(zero); b .; nop
    struct.pack_into("<5I", image, 0, 0x0000000c, 0x34080000 | signature,
                     0xac080100, 0x1000ffff, 0)
    # mfc0 k0,EPC; nop; addiu k0,k0,4; jr k0; rfe
    struct.pack_into("<5I", image, 0x180, 0x401a7000, 0, 0x275a0004, 0x03400008, 0x42000010)
    return image


def make_firmware(work: Path):
    disc = work / "disc-reader"
    disc.mkdir()
    (disc / "openbios.bin").write_bytes(disc_reader_rom())
    full = work / "system"
    full.mkdir()
    # Deliberately store the PAL fixture under the North American filename.
    (full / "scph5501.bin").write_bytes(rom(0x5502))
    (full / "openbios.bin").write_bytes(rom(0xb105))
    other = work / "fallback"
    other.mkdir()
    (other / "scph5501.bin").write_bytes(bytes(512 * 1024))
    (other / "scph5502.bin").write_bytes(b"short")
    (other / "openbios.bin").write_bytes(rom(0xb105))


def disc_reader_rom():
    """Poll the controller, then fetch ISO sector 16 through channel 3."""
    code = [0x3c081f80]  # t0 = MMIO base

    def byte(offset, value):
        code.extend((0x34090000 | value, 0xa1090000 | offset))

    def word(offset, value):
        code.extend((0x3c090000 | (value >> 16), 0x35290000 | (value & 0xffff),
                     0xad090000 | offset))

    def response(interrupt):
        byte(0x1800, 1)
        # lbu t1,flags(t0); nop; andi t1,7; xori t1,interrupt; bnez t1,-5; nop
        code.extend((0x91091803, 0, 0x31290007, 0x39290000 | interrupt, 0x1520fffb, 0))
        byte(0x1803, 7)
        byte(0x1800, 0)

    byte(0x1800, 0)
    for param in (0, 2, 0x16):
        byte(0x1802, param)
    byte(0x1801, 2)  # Setloc 00:02:16
    response(3)
    byte(0x1801, 6)  # ReadN (power-on mode is 2048-byte sectors)
    response(3)
    response(1)
    byte(0x1803, 0x80)
    word(0x10f0, 0x00008000)  # enable channel 3
    word(0x10b0, 0x1000)
    word(0x10b4, 512)
    word(0x10b8, 0x11000000)
    # Poll CHCR busy, then leave a completion signature in RAM.
    code.extend((0x8d0910b8, 0, 0x00094e02, 0x31290001, 0x1520fffb, 0,
                 0x3409cd03, 0xac090100, 0x1000ffff, 0))
    image = bytearray(512 * 1024)
    struct.pack_into(f"<{len(code)}I", image, 0, *code)
    return image
