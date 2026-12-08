import argparse
import hashlib
from pathlib import Path
import struct
import subprocess
import tempfile


BLOCK = 2048
RAW = 2352
CD_UNIT = RAW + 96
SECTORS = 40
ROOT = 20
CONFIG = 21
PROGRAM = 23
SAMPLES = 25
AUDIO_FRAMES = 4
PREGAP = 2
FIXTURES = Path(__file__).resolve().parent / "fixtures"
CHDS = (
    ("ps1.chd", "createcd", "ps1.cue", b"cdzl", 8 * CD_UNIT, CD_UNIT),
    ("ps2.chd", "createdvd", "ps2.iso", b"zlib", 4 * BLOCK, BLOCK),
    ("trailing.chd", "createcd", "trailing-multi.cue", b"cdzl", 8 * CD_UNIT, CD_UNIT),
)
LOOP = struct.pack("<2I", 0x1000FFFF, 0)


def _both(fmt, value):
    return struct.pack("<" + fmt, value) + struct.pack(">" + fmt, value)


def _record(name, lba, size, flags=0):
    record = (
        b"\0\0" + _both("I", lba) + _both("I", size)
        + bytes((100, 1, 1, 0, 0, 0, 0, flags, 0, 0))
        + _both("H", 1) + bytes((len(name),)) + name
    )
    record += bytes(len(record) % 2)
    return bytes((len(record),)) + record[1:]


def _pvd(platform, root, path_size):
    pvd = bytearray(BLOCK)
    pvd[:7] = b"\x01CD001\x01"
    pvd[8:40] = b"PLAYSTATION".ljust(32)
    volume = b"OBELISK_" + platform
    pvd[40:72] = volume.ljust(32)
    pvd[80:88] = _both("I", SECTORS)
    pvd[120:140] = _both("H", 1) * 2 + _both("H", BLOCK) + _both("I", path_size)
    struct.pack_into("<I", pvd, 140, 18)
    struct.pack_into(">I", pvd, 148, 19)
    pvd[156:190] = root
    pvd[190:813] = b" " * (813 - 190)
    pvd[190:318] = volume.ljust(128)
    pvd[574:702] = b"OBELISK MEDIA TEST".ljust(128)
    pvd[813:881] = b"2000010100000000\0" * 2 + (b"0" * 16 + b"\0") * 2
    pvd[881] = 1
    return pvd


def _psx_exe():
    header = bytearray(BLOCK)
    header[:8] = b"PS-X EXE"
    address = 0x80010000
    struct.pack_into("<4I", header, 0x10, address, 0, address, BLOCK)
    struct.pack_into("<I", header, 0x30, 0x801FFF00)
    return bytes(header) + LOOP.ljust(BLOCK, b"\0")


def _ee_elf():
    ident = b"\x7fELF\x01\x01\x01".ljust(16, b"\0")
    address = 0x00100000 + BLOCK
    header = struct.pack(
        "<16sHHIIIIIHHHHHH", ident, 2, 8, 1, address, 52, 0, 0x20920001,
        52, 32, 1, 0, 0, 0,
    )
    load = struct.pack("<8I", 1, BLOCK, address, address, len(LOOP), len(LOOP), 5, 4096)
    return (header + load).ljust(BLOCK, b"\0") + LOOP


def _iso(platform, name, config, program):
    image = bytearray(BLOCK * SECTORS)

    def put(lba, data):
        start = lba * BLOCK
        image[start:start + len(data)] = data

    for lba in (*range(16), *range(SAMPLES, SECTORS)):
        stamp = bytes((lba + 1,)) + b"OBELISK " + platform + b" " + str(lba).encode("ascii") + b"\n"
        put(lba, (stamp * (BLOCK // len(stamp) + 1))[:BLOCK])
    root = _record(b"\0", ROOT, BLOCK, 2)
    for lba, endian in ((18, "<"), (19, ">")):
        path = b"\x01\0" + struct.pack(endian + "IH", ROOT, 1) + b"\0\0"
        put(lba, path)
    put(16, _pvd(platform, root, len(path)))
    put(17, b"\xffCD001\x01")
    put(ROOT, b"".join((
        root, _record(b"\x01", ROOT, BLOCK, 2), _record(name, PROGRAM, len(program)),
        _record(b"SAMPLES.BIN;1", SAMPLES, (SECTORS - SAMPLES) * BLOCK),
        _record(b"SYSTEM.CNF;1", CONFIG, len(config)),
    )))
    put(CONFIG, config)
    put(PROGRAM, program)
    return bytes(image)


def _xa_tables():
    edc, forward, backward = [], [], [0] * 256
    for value in range(256):
        doubled = (value << 1) ^ (0x11D if value & 0x80 else 0)
        forward.append(doubled)
        backward[value ^ doubled] = value
        crc = value
        for _ in range(8):
            crc = (crc >> 1) ^ (0xD8018001 if crc & 1 else 0)
        edc.append(crc)
    return edc, forward, backward


EDC, ECC_F, ECC_B = _xa_tables()


def _ecc(data, major_count, minor_count, major_step, minor_step):
    parity = bytearray(2 * major_count)
    for major in range(major_count):
        index = (major // 2) * major_step + major % 2
        a = b = 0
        for _ in range(minor_count):
            value = data[index]
            index = (index + minor_step) % len(data)
            a = ECC_F[a ^ value]
            b ^= value
        a = ECC_B[ECC_F[a] ^ b]
        parity[major] = a
        parity[major + major_count] = a ^ b
    return parity


def _bcd(value):
    return ((value // 10) << 4) | (value % 10)


def _xa_sector(lba, payload):
    frame = bytearray(RAW)
    frame[:12] = b"\0" + b"\xff" * 10 + b"\0"
    frame[16:24] = b"\0\0\x08\0" * 2
    frame[24:2072] = payload
    crc = 0
    for value in frame[16:2072]:
        crc = (crc >> 8) ^ EDC[(crc ^ value) & 0xFF]
    struct.pack_into("<I", frame, 2072, crc)
    frame[2076:2248] = _ecc(frame[12:2076], 86, 24, 2, 86)
    frame[2248:2352] = _ecc(frame[12:2248], 52, 43, 86, 88)
    minutes, rest = divmod(lba + 150, 60 * 75)
    seconds, frames = divmod(rest, 75)
    frame[12:16] = bytes((_bcd(minutes), _bcd(seconds), _bcd(frames), 2))
    return bytes(frame)


def _sources():
    ps1 = _iso(b"PS1", b"PS1.EXE;1", b"BOOT = cdrom:\\PS1.EXE;1\r\n", _psx_exe())
    ps2 = _iso(b"PS2", b"PS2.ELF;1", b"BOOT2 = cdrom0:\\PS2.ELF;1\r\nVER = 1.00\r\nVMODE = NTSC\r\n", _ee_elf())
    blocks = [ps1[start:start + BLOCK] for start in range(0, len(ps1), BLOCK)]
    pregap = [bytes((0xD0 + i,)) * BLOCK for i in range(PREGAP)]
    # Track 2 has INDEX 00 in its four stored frames. Track 3 has
    # four stored frames plus two unstored PREGAP frames on the timeline.
    trailing_iso = bytearray(ps1)
    trailing_iso[16 * BLOCK + 80:16 * BLOCK + 88] = _both("I", SECTORS + 2 * AUDIO_FRAMES + PREGAP)
    data = b"".join(_xa_sector(i, trailing_iso[i * BLOCK:(i + 1) * BLOCK]) for i in range(SECTORS))
    audio = bytes(AUDIO_FRAMES * RAW)
    return {
        "trailing-reference.iso": bytes(trailing_iso),
        "trailing-data.bin": data,
        "trailing-all.bin": data + audio + audio,
        "trailing-multi.cue": (
            b'FILE "trailing-data.bin" BINARY\n TRACK 01 MODE2/2352\n INDEX 01 00:00:00\n'
            b'FILE "mixed-audio.bin" BINARY\n TRACK 02 AUDIO\n INDEX 00 00:00:00\n INDEX 01 00:00:02\n'
            b'FILE "trailing-audio.bin" BINARY\n TRACK 03 AUDIO\n PREGAP 00:00:02\n INDEX 01 00:00:00\n'
        ),
        "trailing-single.cue": (
            b'FILE "trailing-all.bin" BINARY\n TRACK 01 MODE2/2352\n INDEX 01 00:00:00\n'
            b' TRACK 02 AUDIO\n INDEX 00 00:00:40\n INDEX 01 00:00:42\n'
            b' TRACK 03 AUDIO\n PREGAP 00:00:02\n INDEX 01 00:00:44\n'
        ),
        "trailing-audio.bin": audio,
        "audio-only.cue": b'FILE "mixed-audio.bin" BINARY\n TRACK 01 AUDIO\n INDEX 01 00:00:00\n',
        "ps1.iso": ps1,
        "ps2.iso": ps2,
        "ps1.bin": b"".join(_xa_sector(i, block) for i, block in enumerate(blocks)),
        "discs.m3u": b"#EXTM3U\r\nps1.cue\r\nps1.chd\r\n",
        "ps1.cue": b'FILE "ps1.bin" BINARY\n  TRACK 01 MODE2/2352\n    INDEX 01 00:00:00\n',
        "mixed-audio.bin": bytes(AUDIO_FRAMES * RAW),
        "mixed-data.bin": b"".join(_xa_sector(i, block) for i, block in enumerate(pregap + blocks, AUDIO_FRAMES)),
        "mixed.cue": (
            b'FILE "mixed-audio.bin" BINARY\n  TRACK 01 AUDIO\n    INDEX 01 00:00:00\n'
            b'FILE "mixed-data.bin" BINARY\n  TRACK 02 MODE2/2352\n    INDEX 00 00:00:00\n    INDEX 01 00:00:02\n'
        ),
    }


def _write_images(out, images):
    if out.is_symlink():
        raise ValueError(f"Refusing symlinked output directory: {out}")
    out.mkdir(parents=True, exist_ok=True)
    missing = []
    for name, data in images.items():
        dest = out / name
        if not dest.is_symlink() and not dest.exists():
            missing.append((dest, data))
        elif dest.is_symlink() or not dest.is_file() or dest.stat().st_size != len(data) or dest.read_bytes() != data:
            raise FileExistsError(f"Refusing to overwrite {dest}; choose a fresh directory or remove the file explicitly.")
    for dest, data in missing:
        with dest.open("xb") as stream:
            stream.write(data)


def _chd_assets(directory, sources):
    def cd(raw):
        return b"".join(raw[i:i + RAW] + bytes(CD_UNIT - RAW) for i in range(0, len(raw), RAW))
    logical = {
        "ps1.chd": cd(sources["ps1.bin"]), "ps2.chd": sources["ps2.iso"],
        "trailing.chd": cd(sources["trailing-all.bin"]),
    }
    assets = {}
    for name, _, _, codec, hunk, unit in CHDS:
        path = directory / name
        if not path.is_file():
            raise FileNotFoundError(f"Missing {path}; generate the checked-in assets with --regenerate-chd /path/to/chdman")
        data = path.read_bytes()
        if not (
            len(data) > 124 and data[:16] == b"MComprHD" + struct.pack(">II", 124, 5)
            and data[16:32] == codec + bytes(12) and data[32:40] == struct.pack(">Q", len(logical[name]))
            and data[56:64] == struct.pack(">II", hunk, unit) and data[104:124] == bytes(20)
            and data[64:84] == hashlib.sha1(logical[name]).digest()
        ):
            raise ValueError(f"Stale or unexpected standalone compressed CHD: {path}")
        assets[name] = data
    return assets


def make_boot_disc():
    """BIOS-loaded PS-X EXE with a solid green field and a RAM signature."""
    exe = bytearray(_psx_exe())
    # t0 = GP0/GP1. Set NTSC 256-wide, display origin/ranges and enable it.
    code = [0x3c081f80, 0x35081810]
    for reg, word in ((4, 0x08000000), (4, 0x05000000), (4, 0x06c00200),
                      (4, 0x07040010), (4, 0x03000000), (0, 0xe1000400), (0, 0x0200ff00),
                      (0, 0), (0, 0x00f00100)):
        code.extend((0x3c090000 | (word >> 16), 0x35290000 | (word & 0xffff), 0xad090000 | reg))
    code.extend((0x3c0a8002, 0x3c094344, 0x35294254, 0xad490000, 0x1000ffff, 0))
    struct.pack_into(f"<{len(code)}I", exe, BLOCK, *code)
    config = b"BOOT = cdrom:\\BOOT.EXE;1\r\nTCB = 4\r\nEVENT = 16\r\nSTACK = 801fff00\r\n"
    iso = bytearray(_iso(b"PS1", b"BOOT.EXE;1", config, exe))
    # Synthetic region marker exercises GetID. All payload and artwork are generated.
    stamp = b"          Licensed  by          Sony Computer Entertainment Amer  ica"
    iso[4 * BLOCK:5 * BLOCK] = stamp.ljust(BLOCK, b"\0")
    return bytes(iso)


def make_images(out: Path):
    (out / "disc-boot.iso").write_bytes(make_boot_disc())
    sources = _sources()
    _write_images(out, {**sources, **_chd_assets(FIXTURES, sources)})


def make_sparse_dvd(path: Path, iso: bytes):
    image = bytearray(iso)
    record = image.index(b"PS2.ELF;1", ROOT * BLOCK, (ROOT + 1) * BLOCK) - 33
    original = int.from_bytes(image[record + 2:record + 6], "little")
    length = int.from_bytes(image[record + 10:record + 14], "little")
    blocks = (length + BLOCK - 1) // BLOCK
    high = (1 << 32) // BLOCK + 1
    data = iso[original * BLOCK:(original + blocks) * BLOCK]
    assert len(data) == blocks * BLOCK and data.startswith(b"\x7fELF")
    image[original * BLOCK:(original + blocks) * BLOCK] = bytes(len(data))
    image[record + 2:record + 10] = _both("I", high)
    image[16 * BLOCK + 80:16 * BLOCK + 88] = _both("I", high + blocks)
    with path.open("xb") as sparse:
        sparse.write(image)
        sparse.seek(high * BLOCK)
        sparse.write(data)


def _regenerate(chdman):
    tool = chdman.resolve(strict=True)
    sources = _sources()
    with tempfile.TemporaryDirectory(prefix="obelisk-chd-") as temp:
        work = Path(temp)
        _write_images(work, sources)
        for name, command, source, codec, hunk, _ in CHDS:
            subprocess.run([
                tool, command, "-i", source, "-o", name, "-c", codec.decode("ascii"),
                "-hs", str(hunk), "-np", "1",
            ], cwd=work, check=True)
            subprocess.run([tool, "verify", "-i", name], cwd=work, check=True)
        _write_images(FIXTURES, _chd_assets(work, sources))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description="Generate synthetic optical media for the Obelisk probes.")
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--write-boot-disc", type=Path, metavar="NEW.iso")
    mode.add_argument("--write-draw-benchmark", type=Path, metavar="NEW.exe")
    mode.add_argument("--regenerate-chd", type=Path, metavar="/path/to/chdman")
    try:
        args = parser.parse_args()
        if args.write_boot_disc:
            with args.write_boot_disc.open("xb") as output:
                output.write(make_boot_disc())
        elif args.write_draw_benchmark:
            from ps1_fixtures import draw_benchmark
            with args.write_draw_benchmark.open("xb") as output:
                output.write(draw_benchmark())
        else:
            _regenerate(args.regenerate_chd)
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        raise SystemExit(str(error)) from None
