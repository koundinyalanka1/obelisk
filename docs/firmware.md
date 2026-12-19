# Running PS1 software

## Choose the boot path

A standalone PS-X executable starts at its declared entry point and needs no firmware. A disc boots through the console firmware. A frontend that offers a no-content launch can open the firmware with an empty tray.

For disc boot, the frontend must expose its system directory and grant read access through Libretro VFS. The core reads 512 KiB firmware images and checks their SHA-1 against the [recognized images](../crates/obelisk-core-psx/src/ps1/firmware.rs). Use these conventional filenames in the system directory.

| Filename | Recognized image | Region |
| --- | --- | --- |
| `scph5500.bin` | SCPH-5500 v3.0J | Japan |
| `scph5501.bin` | SCPH-5501 v3.0A or SCPH-1001 v2.2 | North America |
| `scph5502.bin` | SCPH-5502 v3.0E | Europe |
| `openbios.bin` | Recognized RetroPal OpenBIOS build | Fallback |

Automatic selection prefers a recognized Sony image matching the disc region. It can fall back to the recognized OpenBIOS build. An explicit firmware choice restricts the search to that type. If loading fails, the frontend message can distinguish an inaccessible file, an incorrect size, an unknown image and a region mismatch.

## Choose the content file

| Input | Use |
| --- | --- |
| `.exe` | A complete PS-X EXE with valid load addresses and payload |
| `.cue` | A cue sheet with its binary tracks accessible alongside it |
| `.bin` | A complete raw data image with 2,352-byte sectors |
| `.iso` | A cooked image with 2,048-byte sectors |
| `.chd` | A standalone version 5 optical image with a supported codec |
| `.m3u` | A playlist with a relative disc path on each line |

The core inspects boot records and executable bytes to determine the machine. A PS2 disc can be identified but cannot run. For a playlist, use the frontend's disc controls to eject, select another disc and close the tray.

Keep all tracks of a mixed-mode game together. If a single BIN is rejected as incomplete, open the CUE sheet and check each referenced file. On mobile, grant access to the related files through the frontend. Enabling the incomplete-disc option cannot recover missing data or audio tracks.

## Core options

The frontend supplies these values when loading content. Reload after changing a value.

| Key | Default | Other values | Effect |
| --- | --- | --- | --- |
| `obelisk_ps1_bios` | `auto` | `sony`, `openbios` | Choose the firmware search policy |
| `obelisk_ps1_analog` | `digital` | `analog` | Set the power-on mode of a DualShock |
| `obelisk_ps1_filter` | `native` | `pixel`, `sharp`, `smooth`, `enhanced` | Filter the picture at scanout |
| `obelisk_ps1_incomplete_disc` | `disabled` | `enabled` | Allow a verified PS1 boot from certain incomplete images |
| `obelisk_ps1_trace` | `disabled` | `enabled` | Send diagnostic counters to the frontend log |

Pixel doubles each source pixel in both directions. Sharp reconstructs diagonal edges. Smooth reduces small color steps in dithered areas. Enhanced combines Sharp and Smooth. Doubling applies to 15-bit pictures up to 512×312. Larger pictures can still use smoothing. Packed 24-bit video passes through unchanged. The filters preserve the guest drawing resolution and the 4:3 display aspect ratio.

The frontend persists memory card 1 through Libretro save RAM. Save states capture a field boundary and check the machine, disc and controller configuration on restore. Use in-game saves for long-term progress.
