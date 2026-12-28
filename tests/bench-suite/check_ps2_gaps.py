"""Check release probe diagnostics with a synthetic dual-CPU reset program."""
import argparse
import os
from pathlib import Path
import subprocess
import tempfile

from ps2_fixtures import reset_rom, words


def program():
    # The IOP branches past the EE idle loop. The EE touches
    # reserved control registers, then selects two non-cycle events.
    pccr = 0x80000000 | ((9 << 5 | 4) << 10) | (3 << 5 | 4)
    body = words(
        0x40883800, 0x40093800,  # MTC0 / MFC0 register 7
        0x4088c001, 0x4009c001,  # unassigned debug selector
        0x4088c002, 0x4009c002,  # instruction address
        0x4088c007, 0x4009c007,  # data value mask
        0x48c89800, 0x48499800,  # CTC2 / CFC2 register 19
        0x48c8c000, 0x4849c000,  # CTC2 / CFC2 register 24
        0x48c8c800, 0x4849c800,  # CTC2 / CFC2 register 25
        0x48c0e000, 0x4849e000,  # FBRST is implemented
        0x48c80800, 0x48490800,  # VI01 is implemented
        0x3c088000, 0x35080024, 0x4088c800,  # enabled processor cycles
        0x3c088000, 0x35080204, 0x4088c800,  # enabled no-event selector
        0x3c080000, 0x35080044, 0x4088c800,  # CTE disabled
        0x3c080000 | (pccr >> 16), 0x35080000 | (pccr & 0xffff), 0x4088c800,
    ) * 2
    start = words(0x40087800, 0, 0x2409001f, 0x11090003 + len(body) // 4, 0)
    # The IOP addresses a pad, enters configuration mode and tries
    # an unsupported command in each mode twice.
    iop = words(0x3c081f80, 0x35088200)  # SIO2 register base
    for cmd in (0xee, 0xee, 0x43, 0x49, 0x49, 0x41):
        iop += words(0x240903bc, 0xad090068,  # reset queue
                     0x3c090024, 0x35290900, 0xad090000)  # send and receive 9 bytes
        for byte in (1, cmd, 0, int(cmd == 0x43), 0, 0, 0, 0, 0):
            iop += words(0x24090000 | byte, 0xa1090060)
        iop += words(0x240903bd, 0xad090068)
    idle = words(0x1000ffff, 0)
    return reset_rom(start + body + idle + iop + idle)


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
                    if line.startswith(("ps2-gap EE-COP", "ps2-gap EE-PCR",
                                        "ps2-gap EE-debug", "ps2-gap SIO2-pad")))
    expected = [f"ps2-gap EE-COP{cop}-{op} {reg:#010x}" for op in ("read", "write")
                for cop, reg in ((0, 7), (2, 19), (2, 24), (2, 25))]
    expected += [f"ps2-gap EE-debug-{op} 0x00000001" for op in ("read", "write")]
    expected += ["ps2-gap EE-PCR0-event 0x00000003", "ps2-gap EE-PCR1-event 0x00000009"]
    expected += ["ps2-gap SIO2-pad-command 0x000000ee", "ps2-gap SIO2-pad-command 0x00000049"]
    if actual != sorted(expected):
        raise SystemExit(f"Expected each of {sorted(expected)} exactly once, got {actual}")
    print("PS2 probe reported each unsupported control access, event and pad command exactly once")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("probe", type=Path)
    parser.add_argument("--lockstep", action="store_true", help="requires ps2-debug")
    args = parser.parse_args()
    check(args.probe.resolve(), args.lockstep)
