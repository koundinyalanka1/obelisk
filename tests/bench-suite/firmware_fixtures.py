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
