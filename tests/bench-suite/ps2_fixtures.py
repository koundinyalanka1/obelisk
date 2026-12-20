"""Synthetic MIPS executables, vector microcode and dual-CPU reset ROM."""
import struct


def words(*values):
    return struct.pack(f"<{len(values)}I", *values)


def elf(pal):
    entry = 0x100000
    def xy(x, y):
        return (x * 16) | (y * 16 << 16)

    # A sprite overlapped by an alpha-blended triangle, then enough points
    # at the far edge to span two tile-mask words and many swizzled pages.
    packet = [
        (0, 6), (1, 0x803456ab), (5, 0), (5, xy(16, 16)),
        (0, 0x43), (0x42, 0x44), (1, 0x400000ff),
        (5, xy(4, 4)), (5, xy(20, 4)), (5, xy(4, 20)),
        (0, 0), (1, 0x8000ff00),
        *((5, xy(x, 223 if pal else 447)) for x in range(607, 640)),
    ]
    code = words(
        0x24040000 | int(pal), 0x24060000 | int(pal),  # PAL uses interlaced fields
        0x24030002, 0x24050000 | (3 if pal else 2), 0x0000000c,  # SetGsCrt
        0x3c081200, 0x24090001, 0xad090000,  # PMODE.EN1
        0x24091400, 0xad090070,  # DISPFB1.FBW = 10
        0x3c081000, 0x35089000,  # VIF1 channel
        0x3c090010, 0x35290100, 0xad090010,  # MADR
        0x24090000 | (len(packet) + 3), 0xad090020,  # QWC
        0x24090101, 0xad090000,  # CHCR.STR
        0x3c0a7000, 0xad490000, 0xac091000,  # scratchpad and RAM markers
        0x1000ffff, 0,
    )
    # V4-32 UNPACK, a packed A+D GIF packet, then MPG and MSCAL.
    stream = words(
        0x6c000000 | ((len(packet) + 1) << 16),
        0x8000 | len(packet), 0x10000000, 14, 0,
        *(v for reg, value in packet for v in (value, 0, reg, 0)),
        0x4a020000,
        0x800006fc, 0x400002ff,  # XGKICK vi00 / NOP[E]
        0x8000033c, 0x000002ff,  # delay slot
        0x14000000, 0,
    )
    payload = code.ljust(256, b"\0") + stream
    header = struct.pack("<16sHH5I6H", b"\x7fELF\1\1\1", 2, 8, 1, entry, 52, 0,
                         0, 52, 32, 1, 0, 0, 0)
    load = words(1, 256, entry, entry, len(payload), 4096, 7, 16)
    return (header + load).ljust(256, b"\0") + payload


def rom():
    # Both processors enter at BFC00000. PRId selects the IOP routine.
    reset = words(0x401a7800, 0, 0x40087800, 0, 0x2409001f, 0x1109000e, 0,
                  0x3c081c00, 0x8d090100, 0, 0xac091000, 0x8d0a0118,
                  0xac0a1004, 0x8d0a010c, 0xac0a1008, 0x1000fff8, 0)
    # Read the primary volume descriptor into IOP RAM. Select 588 DMA
    # words for raw CD sectors or 516 for framed DVD sectors.
    iop = words(0x3c081f40, 0x24090010, 0xa1092005, 0xa1002005, 0xa1002005,
                0xa1002005, 0x24090001, 0xa1092005, 0xa1002005, 0xa1002005,
                0xa1002005, 0x240b0204, 0x910a200f, 0x24090012, 0x15490003,
                0x24090008, 0x24090007, 0x240b024c, 0xa1092004,
                0x3c081f80, 0x24090100, 0xad0910b0, 0xad0b10b4,
                0x3c090100, 0xad0910b8)
    # One looping ADPCM voice, using the upper MiB of SPU2 RAM. Route the
    # first core into the second before emitting the final stereo output.
    iop += words(0x3c081f90)
    for reg, value in [
        (0x1a8, 8), (0x1aa, 16), (0x1c0, 8), (0x1c2, 16),
        (0x19a, 0x8000), (0x59a, 0x8000), (0x188, 1), (0x190, 1),
        (0x198, 0xc00), (0x598, 12), (0, 0x3fff), (2, 0x3fff), (4, 0x1000),
        (0x760, 0x3fff), (0x762, 0x3fff), (0x788, 0x3fff), (0x78a, 0x3fff),
        (0x790, 0x7fff), (0x792, 0x7fff), (0x1ac, 0x0700),
        *[(0x1ac, 0x1111)] * 7, (0x1a0, 1),
    ]:
        iop += words(0x34090000 | value, 0xa5090000 | reg)
    iop += words(0x1000ffff, 0)
    return reset_rom((reset.ljust(80, b"\0") + iop).ljust(512, b"\0"))


def reset_rom(code, version=b"0160AC20020207"):
    """Wrap a shared EE/IOP reset vector in a minimal ROMDIR."""
    code = code.ljust((len(code) + 15) & ~15, b"\0")
    if len(code) >= 512 * 1024 or len(version) != 14:
        raise ValueError("Invalid reset program or ROMVER")
    directory = b"".join(struct.pack("<10sHI", name, 0, size) for name, size in
                         [(b"RESET", len(code)), (b"ROMDIR", 64), (b"ROMVER", 16), (b"", 0)])
    return (code + directory + version + b"\n\0").ljust(4 << 20, b"\0")


def make(work):
    (work / "ntsc.elf").write_bytes(elf(False))
    (work / "pal.elf").write_bytes(elf(True))
    (work / "PS2_BIOS.bin").write_bytes(rom())
    (work / "PS2_BIOS.NVM").write_bytes(bytes(1024))
