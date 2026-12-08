# Firmware support: Sony BIOS dumps and OpenBIOS

The default core boots PS1 firmware when the frontend offers no-content loading and calls `retro_load_game(NULL)`. The operator’s SCPH-5501 passes its SPU and drive checks and reaches its shell, which frontend input navigates since 1K-a; since 1K-b it formats and reads memory card 1. RetroPal’s OpenBIOS finds no disc and idles with a black display. The diagnostic build uses its 4×4 scene for no-content loads. A verified PS1 disc starts the same firmware with the drive mounted. [Bring-up evidence](session-handoff.md#firmware-through-libretro-on-macos-arm64) · [1K-a receipt](session-handoff.md#phase-1k-a-sio0-and-digital-pads-on-macos-arm64) · [1K-b receipt](session-handoff.md#phase-1k-b-memory-card-1-on-macos-arm64)

## Rules

- PS1 discs boot under real firmware, never by injecting their boot executable into RAM. Direct PS-X EXE homebrew keeps booting without firmware.
- Both kinds of firmware share one boot path. The core maps a 512 KiB image read-only at physical `0x1fc00000` and enters it at `0xbfc00000` with BEV set. It does no high-level BIOS emulation.
- Users dump Sony BIOS files from consoles they own. Sony firmware is copyrighted, so this repository, the core and its packages never contain it; evidence records only hashes.
- OpenBIOS is MIT-licensed firmware from the PCSX-Redux project, and RetroPal already bundles a build. The core still ships no firmware; it loads whatever image the frontend provides.
- Firmware is read like content: through the frontend's system directory and VFS, with no native-path fallback. VFS v1 cannot list directories, so the core opens fixed names instead of scanning.
- Images are identified by their content hash. A file name only tells the core where to look.

## Lookup

The core opens these names in the frontend's system directory. They are the BIOS slots that RetroPal and Beetle PSX already use, so existing files work unchanged.

| File name | Expected content |
|---|---|
| `scph5500.bin` | Sony BIOS, Japan (NTSC-J) |
| `scph5501.bin` | Sony BIOS, North America (NTSC-U/C) |
| `scph5502.bin` | Sony BIOS, Europe (PAL) |
| `openbios.bin` | OpenBIOS |

Each file must be exactly 524,288 bytes. Reads go in bounded chunks of at most 64 KiB, as for executables, into one buffer allocated at load. The handle is closed once the image is loaded, and reset reuses the image without reopening the file.

## Known images

The four Sony entries match the Libretro database, and the operator’s SCPH-5501 matches the North American v3.0A SHA-1. [Upstream System.dat](https://raw.githubusercontent.com/libretro/libretro-database/master/dat/System.dat)

| Model and version | Region | MD5 | SHA-1 |
|---|---|---|---|
| SCPH-5500 v3.0J | NTSC-J | `8dd7d5296a650fac7319bce665a6a53c` | `b05def971d8ec59f346f2d9ac21fb742e3eb6917` |
| SCPH-5501 v3.0A | NTSC-U/C | `490f666e1afb15b7362b406ed1cea246` | `0555c6fae8906f3f09baf5988f00e55f88e9f30b` |
| SCPH-1001 v2.2 | NTSC-U/C | `924e392ed05558ffdb115408c263dccf` | `10155d8d6e6e832d6ea66db9bc098321fb5e8ebf` |
| SCPH-5502/5552 v3.0E | PAL | `32736f17079d0b2b7024407c39bd3050` | `f6bc2d1f5eb6593de7d089c425ac681d6fffd3f0` |

RetroPal also accepts an SCPH-1001 dump in its `scph5501.bin` slot, which is one reason identification uses the hash and not the name. Other Sony models can be added from the same source once they are qualified.

OpenBIOS builds differ from each other, so the table lists the SHA-1 of each qualified build, starting with the one RetroPal bundles: `bfd08f9d5c3def7b5b3662f9ec44af316f95aada` (524,288 bytes; every copy in RetroPal's build tree has this hash). Each additional build needs qualification and a catalog entry. The owner selected known hashes only on 8 December 2026.

## Selection

The core reads `obelisk_ps1_bios` at firmware load. Direct EXEs bypass firmware lookup. The no-disc search order is `scph5501.bin`, `scph5500.bin`, `scph5502.bin`, then `openbios.bin`.

| Option | No-disc load |
|---|---|
| `auto` (default) | First recognized Sony image in slot order. A recognized OpenBIOS is the fallback. |
| `sony` | First recognized Sony image in slot order. |
| `openbios` | Try the OpenBIOS slot first, then the other three for a recognized OpenBIOS. |

The SHA-1 determines the type and region even if an image occupies a different slot. A European image starts in the modeled PAL display mode. Other Sony images and no-disc OpenBIOS start in NTSC. Firmware can then program GP1. The raster still uses the 1I-c clock model.

A refused search reports each slot tried and its failure through a standard `retro_message`. A frontend that omits the option gets `auto`. An invalid value refuses the load. Reset reuses the ROM and preserves the guest RAM address.

For a PS1 disc the core reads the license text at data-track LBA 4. If that text is unrecognized, it uses the Sony product code of the verified boot executable or, when the code is absent, the SDK territory string in the executable header. A localized game can retain its original build's SDK string. The release's product code therefore takes precedence. These sources infer the drive's territory response for a file-backed disc. All sector reads still return the supplied image bytes. A Sony BIOS must match the inferred territory. Under `auto`, the core can use a known OpenBIOS when no matching Sony image is available. If all territory sources are unknown, the drive reports an unrecognized disc. PS2 discs finish identification before PS1 firmware lookup. [PlayStation file formats](https://psx-spx.consoledev.net/cdromfileformats/)

The active reader stays open across reset. Tray operations use the standard Libretro disk control interface. Opening the lid releases the reader, and closing it revalidates the selected image through the frontend VFS. Image replacements must identify as PS1 and match the running Sony firmware’s territory when applicable. The firmware itself stays loaded until unload.

## Incomplete PS1 discs

The `obelisk_ps1_incomplete_disc` option defaults to `disabled`. Set it to `enabled` before loading a PS1 disc to allow an ISO volume that declares missing final tracks. Its directory, boot configuration, executable header and declared payload must still fit in the supplied data. The track table and lead-out describe only the available image. A request for an absent sector returns a CD drive error. This option is fixed across tray changes until the next game load.

A split raw CHD must have matching data formats, adjacent tracks, continuous raw-sector times across the split, and one identified boot volume. The reader skips CHD storage padding. The option leaves PS2 volume and firmware hash checks in force. RetroPal exposes the same setting for local tests with `scripts/probe_obelisk.py --allow-incomplete-disc`. [Tested games](session-handoff.md#retail-ps1-disc-results)

## Achievements, states and memory

- RetroAchievements identifies a PS1 game by the disc's boot executable, so the choice of firmware does not change the game's identity. The firmware image is not part of the achievement memory map.
- Boot timing differs between firmware images. The 1P qualification records which firmware each session used, and achievement support stays off until qualified.
- Save states (1O) record the firmware's SHA-1 and refuse a state made under different firmware.
- The running machine owns one 512 KiB ROM. During lookup, an OpenBIOS found early can occupy another 512 KiB while the core checks a later slot for Sony firmware.
- Skipping the BIOS intro is not part of 1J. If it is added later, it gets its own documented option.

## Tests and evidence for 1J

Machine tests check bounded reads, reset-vector execution, aliases and exception return. The C frontend verifies missing directories and VFS, malformed or unknown images, option handling, NTSC/PAL timing, callback cancellation, handle closure, reset replay and BIOS-independent EXEs. Only the dedicated `firmware-probe` build recognizes the two generated test images.

From the RetroPal checkout on macOS or Linux, run the production core with its read-only VFS and desktop Vulkan probe. The command reads the BIOS in place, repeats the input sequence across two loads and compares the guest RAM and card contents. [Prerequisites and usage](https://github.com/koundinyalanka1/yage/blob/main/docs/ARCHITECTURE.md#testing-obelisk-with-local-bios-and-disc-images)

```sh
python3 scripts/probe_obelisk.py --obelisk ../obelisk --bios "/path/to/SCPH-5501.BIN" --fields 1200
```

The 1J real-image run covered SCPH-5501 and OpenBIOS. PAL startup timing was exercised with a synthetic ROM. The separate machine-level `firmware_bringup` example accepts a single BIOS path and a field limit.

## PS2 (Phase 2)

PS2 has no free replacement firmware, so it needs a Sony BIOS dump from the user. The main ROM is 4 MiB, and dump tools may also produce ROM1, ROM2, EROM, NVM and MEC files. RetroPal's PS2 slot is `PS2_BIOS.bin`. Phase 2 defines the PS2 lookup and table under the same rules: system directory and VFS, identification by hash, and nothing shipped.
