"""Check release probe diagnostics with a synthetic dual-CPU reset program."""
import argparse
import os
from pathlib import Path
import subprocess
import tempfile

from ps2_fixtures import reset_rom, words


def program():
    # The IOP branches straight to the idle loop. The EE touches
    # reserved control registers, then selects two non-cycle events.
    pccr = 0x80000000 | ((9 << 5 | 4) << 10) | (3 << 5 | 4)
    body = words(
        0x40883800, 0x40093800,  # MTC0 / MFC0 register 7
        0x48c89800, 0x48499800,  # CTC2 / CFC2 register 19
        0x48c8c000, 0x4849c000,  # CTC2 / CFC2 register 24
        0x48c0e000, 0x4849e000,  # FBRST
        0x48c80800, 0x48490800,  # VI01 is implemented
        0x3c088000, 0x35080024, 0x4088c800,  # enabled processor cycles
        0x3c088000, 0x35080204, 0x4088c800,  # enabled no-event selector
        0x3c080000, 0x35080044, 0x4088c800,  # CTE disabled
        0x3c080000 | (pccr >> 16), 0x35080000 | (pccr & 0xffff), 0x4088c800,
    ) * 2
    start = words(0x40087800, 0, 0x2409001f, 0x11090001 + len(body) // 4, 0)
    return reset_rom(start + body + words(0x1000ffff, 0))


def check(probe, lockstep):
    env = {k: v for k, v in os.environ.items() if not k.startswith("OBELISK_")}
    if lockstep:
        env["OBELISK_PS2_LOCKSTEP"] = "1"
    with tempfile.TemporaryDirectory() as d:
        rom = Path(d) / "PS2_BIOS.bin"
        rom.write_bytes(program())
        rom.with_suffix(".NVM").write_bytes(bytes(1024))
        result = subprocess.run([probe, rom, "-", "1", "-"], env=env, text=True,
                                stderr=subprocess.PIPE, check=True, timeout=30)
    actual = sorted(line for line in result.stderr.splitlines()
                    if line.startswith(("ps2-gap EE-COP", "ps2-gap EE-PCR")))
    expected = [f"ps2-gap EE-COP{cop}-{op} {reg:#010x}" for op in ("read", "write")
                for cop, reg in ((0, 7), (2, 19), (2, 24), (2, 28))]
    expected += ["ps2-gap EE-PCR0-event 0x00000003", "ps2-gap EE-PCR1-event 0x00000009"]
    if actual != sorted(expected):
        raise SystemExit(f"Expected each of {sorted(expected)} exactly once, got {actual}")
    print("PS2 probe reported each unsupported control access and event exactly once")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("probe", type=Path)
    parser.add_argument("--lockstep", action="store_true", help="requires ps2-debug")
    args = parser.parse_args()
    check(args.probe.resolve(), args.lockstep)
