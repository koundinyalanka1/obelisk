"""Build the 40-sector homebrew fixture and its separate test ROM."""
from pathlib import Path
import sys

from media_fixtures import SECTORS, _iso
from ps2_fixtures import reset_rom

out = Path(sys.argv[1])
if SECTORS != 40:
    raise ValueError("Update the reset vector and loader for the new disc layout")
elf = (out / "afterglow.elf").read_bytes()
image = _iso(b"PS2", b"AFTER.ELF;1", b"BOOT2 = cdrom0:\\AFTER.ELF;1\r\n", elf)
(out / "afterglow.iso").write_bytes(image)
system = out / "test-system"
system.mkdir(exist_ok=True)
(system / "ps2-bios.bin").write_bytes(reset_rom((out / "reset.bin").read_bytes(), b"0001AT20261220"))
