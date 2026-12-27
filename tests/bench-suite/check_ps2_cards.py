"""Check private card persistence with a synthetic ROM and two probe processes."""
import argparse
import os
from pathlib import Path
import subprocess
import tempfile

from ps2_fixtures import reset_rom, words


def check(probe):
    with tempfile.TemporaryDirectory() as folder:
        work = Path(folder)
        rom = work / "PS2_BIOS.bin"
        rom.write_bytes(reset_rom(words(0x1000ffff, 0)))
        rom.with_suffix(".NVM").write_bytes(bytes(1024))

        def run(success=True, fields=1, **options):
            env = {k: v for k, v in os.environ.items() if not k.startswith("OBELISK_")}
            env.update({"OBELISK_PS2_" + k: str(v) for k, v in options.items()})
            result = subprocess.run([probe, rom, "-", str(fields), "-"], env=env, text=True,
                                    capture_output=True, timeout=30)
            if (result.returncode == 0) != success:
                raise SystemExit(f"Unexpected exit {result.returncode} for {options}: {result.stderr}")

        first, second = work / "first.bin", work / "second.bin"
        state = work / "initial.state"
        run(CARD_OUT=first, SAVE=f"0:{state}")
        if not first.is_file() or first.stat().st_size != 8 << 20:
            raise SystemExit("Missing or incomplete raw card")
        data = bytearray(first.read_bytes())
        # Changing cards under live firmware can overwrite an unrelated
        # file using a stale copy of the allocation table.
        data[-16:] = bytes(range(16))
        first.write_bytes(data)
        run(False, CARD_IN=first, CARD_OUT=second, LOAD=f"0:{state}")
        if second.exists():
            raise SystemExit("A mismatched card was exported")
        legacy = work / "legacy.state"
        run(SAVE=f"0:{legacy}")
        run(LOAD=f"0:{legacy}")
        run(False, CARD_OUT=second, LOAD=f"0:{legacy}")
        run(False, CARD_IN=first, LOAD=f"0:{legacy}")
        paired = work / "paired.state"
        run(fields=2, CARD_IN=first, SAVE=f"0:{paired}", EVERY=f"1:{work}")
        for index, snapshot in enumerate((paired, work / "f1.state")):
            saved = work / f"from-{index}.bin"
            run(fields=index + 1, CARD_OUT=saved, LOAD=f"{index}:{snapshot}")
            if saved.read_bytes() != data or first.read_bytes() != data:
                raise SystemExit("Snapshot did not restore the card")
        # A second-generation snapshot must keep the pairing even when
        # neither raw card option is set.
        chained = work / "chain.state"
        run(LOAD=f"0:{paired}", SAVE=f"0:{chained}")
        run(LOAD=f"0:{chained}", CARD_OUT=second)
        if second.read_bytes() != data:
            raise SystemExit("Lost the card in a later snapshot")
        run(False, CARD_IN=first, SAVE=f"0:{first}")
        with paired.open("r+b") as f:
            f.truncate(paired.stat().st_size - 1)
        run(False, LOAD=f"0:{paired}")
        run(False, CARD_OUT=first)
        if first.read_bytes() != data:
            raise SystemExit("An existing output was overwritten")
        for bad in (data[:-1], data + b"x"):
            second.write_bytes(bad)
            run(False, CARD_IN=second, CARD_OUT=work / "bad.bin")
            if (work / "bad.bin").exists():
                raise SystemExit("Exported an invalid card")
    print("PS2 card import, snapshot pairing and output protection passed")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("probe", type=Path)
    check(parser.parse_args().probe.resolve())
