# Boot firmware and disc selection

A PS1 disc boots the BIOS from the R3000A reset vector at `0xbfc00000`. The machine maps 512 KiB of ROM at physical `0x1fc00000`. The BIOS initializes the guest hardware and reads the mounted disc through the emulated controller. A standalone PS-X EXE can enter at its own entry point without firmware. The normal no-content path boots the firmware shell. The diagnostic configuration has its own no-content workload. [Firmware loader](../crates/obelisk-core-psx/src/firmware.rs) · [Board reset](../crates/obelisk-core-psx/src/ps1/firmware.rs)

## Recognized images

The frontend exposes a system directory and read-only VFS. Obelisk opens known slot names, requires exactly 524,288 bytes and identifies the bytes by SHA-1. The file name alone does not establish the model or region. OpenBIOS is distributed with RetroPal under its own license. Obelisk packages contain the core. An operator supplies any retail firmware used for a run.

| System-directory slot | Recognized image | SHA-1 |
|---|---|---|
| `scph5500.bin` | SCPH-5500 v3.0J, Japan | `b05def971d8ec59f346f2d9ac21fb742e3eb6917` |
| `scph5501.bin` | SCPH-5501 v3.0A, North America | `0555c6fae8906f3f09baf5988f00e55f88e9f30b` |
| `scph5501.bin` | SCPH-1001 v2.2, North America | `10155d8d6e6e832d6ea66db9bc098321fb5e8ebf` |
| `scph5502.bin` | SCPH-5502/5552 v3.0E, Europe | `f6bc2d1f5eb6593de7d089c425ac681d6fffd3f0` |
| `openbios.bin` | Qualified RetroPal OpenBIOS build | `bfd08f9d5c3def7b5b3662f9ec44af316f95aada` |

At load, `obelisk_ps1_bios=auto` prefers recognized Sony firmware and can fall back to recognized OpenBIOS. For a no-disc load, the Sony slot search order is 5501, 5500, 5502. `sony` restricts selection to Sony images. `openbios` gives the OpenBIOS slot priority and requires the recognized OpenBIOS image. Unknown options or missing compatible images produce a frontend error. Reset reuses the loaded firmware. [Selection implementation](../crates/obelisk-core-psx/src/firmware.rs)

## Mounted media

The identifier examines the data track, ISO9660 boot configuration and referenced executable. The disc's license sector supplies the territory when recognized. The verified boot product code and then its SDK territory string provide fallbacks. Sony firmware must match the disc territory. The drive reads the original image through the VFS, including the sibling BINs named in a CUE. A playlist supplies disc choices through disk control. Replacing a disc must preserve compatibility with the current machine and firmware. [Track reader](../crates/obelisk-media/src/tracks.rs) · [ISO identification](../crates/obelisk-media/src/iso.rs) · [Tray and playlist](../crates/obelisk-core-psx/src/playstation/disks.rs)

Strict loading checks the image bounds. The load-time opt-in `obelisk_ps1_incomplete_disc=enabled` permits supported PS1 images whose declared volume extends past the supplied tracks. Boot metadata and payload must still fit. The drive signals an error if the guest later requests a missing sector. Contra and Doom in the private corpus require this option. Record it with the image and firmware on each replay. [Replay corpus](measurements/ps1-25-game-replays.md)

## Reproducing a boot

From RetroPal's checkout, point the probe at the firmware or at a disc and its system directory. Use its private LFS instructions to fetch a complete title. Use the same firmware bytes, card state and input sequence on both sides of a timing comparison. Firmware and drive state affect where a fixed input lands. PS2 identification ends after the media probe and has no guest BIOS boot in Obelisk. [RetroPal probe and media setup](https://github.com/koundinyalanka1/yage/blob/main/docs/ARCHITECTURE.md#private-ps1-test-media)

```sh
python3 scripts/probe_obelisk.py --bios /path/to/scph5501.bin --fields 1200
python3 scripts/probe_obelisk.py --rom /path/to/game.cue --system-dir /path/to/system --fields 1200
```
