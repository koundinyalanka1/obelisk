# Firmware and media

## PS1 boot

A standalone PS-X executable starts at its declared entry point and needs no firmware. A disc boots through the console firmware. A frontend that offers a no-content launch can open the firmware with an empty tray.

For disc boot, the frontend must expose its system directory and grant read access through Libretro VFS. The core reads 512 KiB firmware images and checks their SHA-1 against the [recognized images](../crates/obelisk-core-psx/src/ps1/firmware.rs). Use these conventional filenames in the system directory.

| Filename | Recognized image | Region |
| --- | --- | --- |
| `scph5500.bin` | SCPH-5500 v3.0J | Japan |
| `scph5501.bin` | SCPH-5501 v3.0A or SCPH-1001 v2.2 | North America |
| `scph5502.bin` | SCPH-5502 v3.0E | Europe |
| `openbios.bin` | Recognized RetroPal OpenBIOS build | Fallback |

Automatic selection prefers a recognized Sony image matching the disc region. It can fall back to the recognized OpenBIOS build. An explicit firmware choice restricts the search to that type. If loading fails, the frontend message can distinguish an inaccessible file, an incorrect size, an unknown image and a region mismatch.

## Experimental PS2 boot

A standalone little-endian 32-bit MIPS ELF starts directly without firmware. The loader checks segment bounds and the executable entry point. Direct boot has limited kernel calls and no running IOP firmware. Programs that rely on system modules may stop or wait indefinitely.

The [playable example](building.md#playable-ps2-example) can also boot from a generated 40-sector ISO. Its dedicated reset program lives in `target/ps2-examples/test-system/` and only handles the example disc layout. Use that directory only for the example disc.

Place a 4 MiB ROM0 dump from your console in the frontend system directory. The loader checks the reset instruction, ROM directory and ROMVER. It accepts branch stubs and processor identification reads at reset, and both 14-byte and padded 16-byte ROMVER records.

The loader searches these groups in order and prefers a match for the disc region.

| Region | Filenames in search order |
| --- | --- |
| RetroPal import | `PS2_BIOS.bin` |
| North America | `scph39001.bin`, `scph70012.bin` |
| Europe | `scph39004.bin`, `scph70004.bin`, `scph30004r.bin`, `SCPH-70004_BIOS_V12_PAL_200.BIN`, `PS2 Bios 30004R V6 Pal.bin` |
| Japan | `scph39000.bin`, `scph70000.bin`, `scph10000.bin` |
| Any | `ps2-bios.bin` |

In RetroPal, import the dump in the PlayStation 2 BIOS settings. The optional **PlayStation 2 settings** slot stores the matching console's 1 KiB preferences as `PS2_BIOS.NVM`. Without that file the BIOS may start its language and time-zone setup.

The optional companion file has the same stem and a `.NVM` or `.nvm` extension. For example, name the settings for `scph39001.bin` as `scph39001.NVM`. The core reads configuration blocks from an exact 1,024-byte file. Settings changes survive a console reset in the current session and are included in save states. The core never writes to the companion file.

Automatic selection uses the product region when recognized. Strict mode requires a known region that matches the firmware for the initial disc, every playlist entry and every replacement. Any-region mode prefers a match and allows another valid image as a fallback.

For a firmware-only boot in the production core, select **ps2** under **Console for no-content launch** and start without content. This uses the first valid ROM0 and initializes an empty drive. The diagnostic build reserves no-content launch for graphics tests.

Manual tests reached the Browser and System Configuration menu with North American 1.60 and European 2.00 firmware. For menu navigation, select **DualShock** on port 1 and set **DualShock mode at power-on** to **analog**. The tested menus accepted directional input with this setup. The default digital pad did not move the North American menu selection. Entering Browser with Cross produced a black screen on the North American firmware. The main menu is the last verified interactive screen for that firmware with an empty drive.

### Retail disc tests

The [headless probe](building.md#local-ps2-firmware-test) booted eight disc images from reset with matching ROM0 images. Each run used an analog DualShock on port 1 and a formatted memory card in slot 1. Longer playback and input tests resumed from local snapshots. These observations cover the tested scenes only.

| Disc | Firmware | Observed result |
| --- | --- | --- |
| Dragon Ball Z Budokai Tenkaichi 3 (US) | North American 1.60 | Accepted the card. New Game led to Dragon History and the first battle. Square produced a kick where an idle replay stayed in stance. Start paused the fight. Some character geometry disappeared during attacks. |
| Naruto Shippuden Ultimate Ninja 5 (Europe) | European 1.60 | Accepted the card and language selection. New Game and a scripted skip reached village dialogue. Cross advanced the conversation and triggered jumps after the tutorial. The village replay now shows the road, sidewalks, buildings and shadows after the VU register copy correction. |
| Robot Wars Arenas of Destruction (UK) | European 1.60 | Reached the title screen, played the attract movie from CD and saved a player on the emulated card. Enter Robot advanced to the tournament battle board and the arena. Driving changed the position of the robot relative to an idle replay. Start paused the bout. Both runs produced audio. |
| Grand Theft Auto Vice City (Europe 3.00) | European 2.00 | Continued past the loading screen and Marco’s Bistro with subtitles and audio. In the street tutorial, Triangle entered the first car. Holding Cross drove it out of the alley. |
| Grand Theft Auto San Andreas (Europe 2.01) | European 2.00 | Played the credits and reached the airport scene with subtitles. Skipping the scene led to the bicycle tutorial in Jefferson. Square made CJ jump. Start opened the map and resumed play. A replay from field 9,500 passed the former EE load fault at `0x001cccd8` and continued through field 9,800 with nonzero audio. The earlier 40-field street benchmark was silent. |
| The Simpsons Hit & Run (US) | North American 1.60 | Showed the legal screen and publisher logos, then played the opening movie. The legal screen draws repeatedly and runs particularly slowly. The movement tutorial displayed the yard and characters. From the same checkpoint, a stick and Cross input made the player jump while an idle replay stayed on the ground. Both produced audio. |
| Tenchu Wrath of Heaven (Europe) | European 1.60 | With two analog controllers, Versus reached a split-screen Village match. Replaying from the same checkpoint with the left stick forward and Cross on either port moved the corresponding player. Both runs and an idle control generated 39,360 nonzero stereo frames over 41 fields. Story mode still stalled in the forest, where Start paused and resumed the scene. |
| Fullmetal Alchemist 3 (English v1.1, co-op story variant) | Japanese 1.00 | Played the opening movie with English subtitles. New Game reached the movement tutorial. Holding the left stick forward made the player run, and Cross triggered a jump. The field 7,350 replay had nonzero stereo audio, while an earlier tutorial interval was silent. |

In an earlier 3,000-field run without input, the Vice City and San Andreas runs had requested 11,062 and 11,249 sectors respectively. Both were reading their second movie. Vice City had a black transition at that field and a visible picture again by field 3,300. Robot Wars requested 49,584 sectors over the same interval.

The initial eight short [replay benchmarks](building.md#ps2-replay-benchmarks) used 40 fields each. The serial renderer, the graphics worker and CPU replay of deferred draws produced identical pixel and stereo fingerprints for each scene. The same windows on a physical Android phone matched those fingerprints before the vector timing and sprite coordinate corrections. Every commercial scene ran below its native field rate. The San Andreas street scene and the Simpsons legal screen produced silence during those windows. A count of audio frames alone cannot establish that the game was audible.

The core reports the first unsupported drive command to the frontend once after each mount or reset. The [headless probe](building.md#local-ps2-firmware-test) reports the command and separates guest sector requests from the initial media identification reads.

### Gameplay benchmark on Android

On 20 December 2026 the headless probe replayed 40 fields of scripted gameplay per title on an arm64 Moto G60. Both runs used the graphics worker and software scanout. The baseline used the four-buffer queue at `df6e4ff`. The second run used 64 packed buffers at `1498a29`. Rates measure guest fields per wall-clock second. The final three columns describe the second run.

| Scene | Native Hz | Baseline fields/s | Packed fields/s | p95 ms | Changed scanouts / 39 | Nonzero stereo frames / total |
|---|---:|---:|---:|---:|---:|---:|
| Dragon Ball Z, first battle | 59.94 | 2.45 | 3.76 | 527 | 19 | 32,032 / 32,032 |
| Naruto, village | 50 | 3.41 | 4.32 | 476 | 19 | 38,400 / 38,400 |
| Robot Wars, arena | 50 | 1.59 | 1.95 | 531 | 39 | 38,384 / 38,400 |
| Vice City, driving | 50 | 2.44 | 2.72 | 476 | 38 | 38,400 / 38,400 |
| San Andreas, bicycle tutorial | 50 | 1.95 | 2.36 | 715 | 19 | 38,395 / 38,400 |
| The Simpsons, yard | 59.94 | 1.14 | 1.65 | 709 | 36 | 32,032 / 32,032 |
| Tenchu, split-screen Versus | 50 | 2.67 | 3.82 | 295 | 39 | 38,400 / 38,400 |
| Fullmetal Alchemist 3, movement tutorial | 59.94 | 2.82 | 3.51 | 461 | 20 | 32,032 / 32,032 |

All eight pixel and stereo fingerprints matched the host for both builds. The host also produced identical saved states across the queue change after eight fields per scene. The phone missed at least 32 of 40 native field deadlines in every scene. These short windows cover less than a second of guest time. Interlacing can change a scanout even when the game repeats a frame. The measurements exclude frontend presentation and speaker playback. Sustained real-time play, input latency and continuous audible output remain unverified.

#### PATH3 transfer comparison

The same phone replayed the 40-field windows with both threads restricted to the two performance cores. The comparison alternated which build ran first between games. Both builds used the packed queue. The second build grouped eligible image transfers as in `5dcfaa4`. The affinity setting applies only to this comparison. Each cell represents one run, so small differences may reflect device load.

| Scene | Individual transfers, fields/s | Grouped transfers, fields/s | Grouped p95 ms |
|---|---:|---:|---:|
| Dragon Ball Z | 3.72 | 3.77 | 526 |
| Naruto | 4.23 | 4.29 | 483 |
| Robot Wars | 1.78 | 2.00 | 525 |
| Vice City | 2.68 | 2.70 | 480 |
| San Andreas | 2.38 | 2.35 | 784 |
| The Simpsons | 1.58 | 1.67 | 700 |
| Tenchu | 3.82 | 4.04 | 302 |
| Fullmetal Alchemist 3 | 3.46 | 3.47 | 525 |

Both builds matched the host pixel and stereo fingerprints in all eight scenes. The slowest grouped run took almost 24 seconds for 40 fields of The Simpsons, about 0.67 seconds of guest time.

#### Local gameplay checkpoint

The same 40-field gameplay windows ran on an Apple M4 Pro at `cb371dd` with the graphics worker and software scanout. These host measurements include the high-byte palette and EE timer changes made after the phone tests. Each scene matched the video and stereo fingerprints from `58b8f6d` and reproduced the saved state after eight fields. The phone measurements above predate both changes.

| Scene | Host fields/s | p95 ms |
|---|---:|---:|
| Dragon Ball Z | 17.31 | 116.11 |
| Naruto | 16.58 | 126.37 |
| Robot Wars | 7.70 | 137.52 |
| Vice City | 11.50 | 115.65 |
| San Andreas | 10.18 | 166.21 |
| The Simpsons | 6.43 | 174.33 |
| Tenchu | 16.31 | 62.33 |
| Fullmetal Alchemist 3 | 14.54 | 109.57 |

#### IOP clock and EE memory transfer tests

New checkpoints covered the same eight gameplay scenarios at different points in
each game. The two builds below used identical starting states and controller
scripts. Each column reports the median of four 40-field runs on an Apple M4
Pro with the graphics worker and software scanout. The order of the builds
was reversed between runs. The p95 column gives the median of the four
per-run 95th percentiles at `9d74b83`.

| Scene | `bcbb0d6` fields/s | `9d74b83` fields/s | p95 ms | Changed scanouts / 39 | Nonzero stereo frames / total |
|---|---:|---:|---:|---:|---:|
| Dragon Ball Z | 16.28 | 16.64 | 118.40 | 19 | 32,022 / 32,032 |
| Naruto | 15.95 | 16.09 | 125.92 | 20 | 38,400 / 38,400 |
| Robot Wars | 7.88 | 8.55 | 126.28 | 39 | 38,387 / 38,400 |
| Vice City | 13.18 | 13.71 | 97.81 | 39 | 38,400 / 38,400 |
| San Andreas | 16.73 | 17.68 | 126.00 | 20 | 38,390 / 38,400 |
| The Simpsons | 6.62 | 7.26 | 156.60 | 36 | 32,032 / 32,032 |
| Tenchu | 16.49 | 17.31 | 59.41 | 39 | 38,400 / 38,400 |
| Fullmetal Alchemist 3 | 15.33 | 16.09 | 99.65 | 20 | 32,032 / 32,032 |

All eight scenes matched the baseline video and stereo fingerprints. In
separate checks the saved machine states matched byte for byte after 40
fields, and the input and idle runs produced different pictures in every
scene. In Vice City, grouping unaligned transfers across IOP ticks had delayed
a DMA interrupt by 14 ticks even when the first pictures and audio matched.
The EE now limits grouping to the current IOP clock window.

Each test spans less than one second of guest time. Even the fastest run
falls short of native timing. Repeated scanouts reduce the number of distinct
pictures, and the headless audio measurements do not test speaker playback.
The phone results above predate these changes.

#### VIF1 waits, controller response and GPU output

Replaying all eight routes from power-on at `9c137e9`, `0bed9a7` and `fe7bcfe`
reproduced all 43 saved checkpoints across 64,110 guest fields per build.
The performance tests below started at the gameplay checkpoints.
The scheduler in `1801548` can group up to
32 EE cycles while VIF1 waits on VU1. A full AutoDMA buffer on either
SPU2 core can stay blocked until the next sample or register access.
Treating every active sound channel as immediately ready had excluded
Vice City, Naruto, Dragon Ball Z and Tenchu from this optimization.

The EE in `0bed9a7` groups operations on an idle VU0 and accesses main
RAM directly. The scheduler in `4461d8d` follows VU1 branches when earlier
pairs leave their inputs unchanged. The change in `fe7bcfe` also groups
VIF1 uploads while VU1 is idle.
The Simpsons transfers data through a circular buffer. Its tag address
can stay constant during a referenced payload but moves during inline
CNT and END transfers. Checking that distinction preserves polling loops.
At `3baa552` a stable PATH1 packet can overlap a VIF1 upload. The GS
reads each quadword before a simultaneous upload to the same VU1 memory.

Each pair below gives guest fields per second before and after a change
on an Apple M4 Pro with the graphics worker and software scanout. Each
comparison used two 40-field runs per build, reversing the order on the
second pass. The table shows medians. The two `fe7bcfe` columns come from
separate comparisons. The p95 column gives the median of the two
95th-percentile field times for `3baa552`.

A separate check compared each field with an idle-controller replay. All
eight games read the new input over SIO2 in the field where the script
changed it. The last column counts guest fields from that change to the
first different picture.

| Scene | Guest Hz | `9c137e9` → `1801548` | `0bed9a7` → `fe7bcfe` | `fe7bcfe` → `3baa552` | p95 ms | Unique scanouts / 40 | Fields to visible change |
|---|---:|---:|---:|---:|---:|---:|---:|
| Dragon Ball Z | 59.94 | 15.96 → 16.84 | 18.47 → 18.66 | 18.54 → 18.62 | 105.18 | 20 | 12 |
| Naruto | 50 | 15.76 → 17.06 | 18.26 → 18.52 | 18.22 → 18.66 | 108.46 | 21 | 5 |
| Robot Wars | 50 | 8.24 → 8.76 | 9.24 → 9.44 | 9.36 → 9.46 | 115.14 | 40 | 4 |
| Vice City | 50 | 13.28 → 13.84 | 14.88 → 14.85 | 14.71 → 14.79 | 87.18 | 40 | 2 |
| San Andreas | 50 | 17.51 → 18.54 | 19.02 → 19.32 | 19.26 → 19.26 | 120.21 | 21 | 9 |
| The Simpsons | 59.94 | 7.08 → 7.72 | 7.99 → 8.28 | 8.24 → 8.40 | 138.38 | 37 | 2 |
| Tenchu | 50 | 16.67 → 17.74 | 19.00 → 19.31 | 19.22 → 19.70 | 52.58 | 40 | 4 |
| Fullmetal Alchemist 3 | 59.94 | 15.96 → 17.28 | 18.32 → 18.56 | 18.40 → 18.40 | 89.71 | 21 | 5 |

At `3baa552` these windows yielded about 7.8 to 19.7 distinct scanouts
per host second. Vice City was 0.2% slower in the second comparison.
The third comparison ranged from effectively unchanged in San Andreas
and Fullmetal Alchemist 3 to a 2.5% increase in Tenchu.
These short samples cannot establish sustained real-time gameplay.
A changed scanout can include interlacing effects. The guest
offsets exclude physical controller, display and audio latency. All eight
states matched byte for byte after 180 fields. Picture and stereo
fingerprints also matched through field 181 of each replay.

#### Indexed colors and transfers to the GS

The renderer in `db4d12e` precomputes palette addresses while reading
colors from live VRAM. Most routes used 32-bit CSM1 palettes. Robot Wars
used a 16-bit CSM2 palette, where TEXCLUT selects the row. Computing the
row address once per sample reduced graphics worker time in that scene
from 65.59 to 62.85 ms per field in a separate instrumented comparison.

At `97f043c`, the scheduler groups DIRECT and DIRECTHL data within a GIF
packet. Images, register lists and packed register writes have different
boundaries. SIGNAL, FINISH and LABEL still execute at the original bus
cycle. The two comparisons below used the same M4 Pro protocol as above.
The final two columns refer to `97f043c`.

| Scene | `3baa552` → `db4d12e` fields/s | `db4d12e` → `97f043c` fields/s | p95 ms | Distinct scanouts/s |
|---|---:|---:|---:|---:|
| Dragon Ball Z | 18.82 → 18.84 | 18.89 → 19.58 | 100.36 | 9.79 |
| Naruto | 18.80 → 18.81 | 18.78 → 19.31 | 104.84 | 10.14 |
| Robot Wars | 9.50 → 9.58 | 9.56 → 9.60 | 112.70 | 9.60 |
| Vice City | 14.90 → 15.30 | 15.36 → 15.46 | 82.50 | 15.46 |
| San Andreas | 19.44 → 20.12 | 20.16 → 20.14 | 112.10 | 10.57 |
| The Simpsons | 8.40 → 8.56 | 8.59 → 8.59 | 134.89 | 7.95 |
| Tenchu | 19.96 → 20.27 | 20.30 → 20.30 | 50.37 | 20.30 |
| Fullmetal Alchemist 3 | 18.52 → 18.58 | 18.60 → 19.07 | 85.82 | 10.01 |

Fewer bus grants did not always shorten a field. San Andreas measured
0.1% slower in the second comparison, and the rates in The Simpsons and
Tenchu were unchanged to two decimal places. Every scene still exceeded
the native field time budget.

#### Alpha-tested sprites and EE loop detection

Two 120-field runs per build revisited the three near-flat transfer
results above, reversing the order for the second pass. From `db4d12e`
to `97f043c`, The Simpsons went from 8.70 to 8.75 fields/s, Tenchu
from 21.24 to 21.25 and San Andreas from 19.18 to 19.12.

At `1a84eca` the GS reuses texture coordinates across rows of sprites
that need per-pixel alpha tests. At `279083b` the EE checks the opcode
before testing whether an instruction can start a recognized idle or
polling loop. The first two columns of rates use the paired 40-field
protocol above. The other columns are from a single longer run per scene
at `279083b`, timed one game at a time on the M4 Pro. Each used the
alternating input script over 500 PAL or 600 NTSC fields. Late fields
exceeded their native 20 ms or 16.68 ms budget. The last column divides
the number of unique scanout fingerprints by measured host seconds.

| Scene | `97f043c` → `1a84eca` fields/s | `1a84eca` → `279083b` fields/s | Long run fields/s | p95 ms | Late fields | Unique scanouts | Distinct scanouts/s |
|---|---:|---:|---:|---:|---:|---:|---:|
| Dragon Ball Z | 19.54 → 20.82 | 20.72 → 21.02 | 18.79 | 140.38 | 300 / 600 | 300 | 9.40 |
| Naruto | 19.18 → 20.24 | 20.26 → 20.41 | 22.05 | 96.63 | 250 / 500 | 251 | 11.07 |
| Robot Wars | 9.62 → 9.92 | 9.88 → 10.06 | 9.95 | 110.01 | 500 / 500 | 500 | 9.95 |
| Vice City | 15.38 → 15.42 | 15.34 → 15.80 | 14.40 | 89.46 | 495 / 500 | 499 | 14.37 |
| San Andreas | 20.12 → 20.23 | 20.08 → 20.18 | 17.90 | 119.18 | 312 / 500 | 251 | 8.99 |
| The Simpsons | 8.58 → 8.59 | 8.56 → 8.70 | 8.86 | 132.60 | 600 / 600 | 536 | 7.91 |
| Tenchu | 20.34 → 21.13 | 21.10 → 21.30 | 23.34 | 47.48 | 500 / 500 | 500 | 23.34 |
| Fullmetal Alchemist 3 | 19.10 → 19.14 | 19.12 → 19.36 | 20.50 | 83.79 | 600 / 600 | 301 | 10.28 |

The longer runs still missed real time in every game. For example, Dragon
Ball Z produced 300 different pictures in 600 fields. Half the fields
exceeded the NTSC budget, and the 95th percentile reached 140.38 ms.
A controller comparison with idle input confirmed the same first visible
responses as above, two to twelve fields after the script changed input.

Successive ten-second gameplay checks compared `0bed9a7`, `3baa552`,
`97f043c`, `1a84eca` and `279083b`.
The script alternated stick directions, neutral input and repeated
button presses. All 4,300 fields matched on picture and stereo fingerprints,
including 3,841,440 stereo sample frames. Every field contained nonzero
audio. Controller responses matched and all eight final machine states
were byte-identical. This checks the generated audio before host playback.

The Android ARM64 builds of `3baa552`, `db4d12e`, `97f043c`, `1a84eca`
and `279083b` ran in a local Android 16 emulator with 16 KiB pages. For
each build, 320 gameplay fields matched the corresponding Mac build on
picture and stereo fingerprints and SIO2 controller responses.
The earlier Moto G60 measurements remain the latest physical phone results.

A separate local Metal check on the M4 Pro compared the compute and
fragment scanout paths with software for the same 320 fields. Each path
matched all 91,041,280 pixels and the entire 4 MiB of GS memory after
each field. Repeats of the compute check at `3baa552`, `db4d12e`, `97f043c`,
`1a84eca` and `279083b` also matched.
Only Naruto and Fullmetal Alchemist 3 had deferred draws at
scanout, with 4,520 records across 40 fields. The other fields exercised
GPU scanout of draws already resolved on the CPU. This check measured
output agreement, with a full upload and readback for validation.

#### Blending, texture reads and triangle coverage

At `e112736`, the GS blends three color channels in independent integer
lanes for common additive operations. Single-texel reads specialize both
color and depth formats. At `7f7c959`, the renderer checks depth and
destination alpha before interpolating the remaining triangle attributes.
It also checks the scanline mask once per row of the clipped span.

The table uses the paired 40-field M4 Pro runs described above. The two
measurements of `e112736` come from separate runs. The last two columns
refer to `7f7c959`.

| Scene | `279083b` → `e112736` fields/s | `e112736` → `7f7c959` fields/s | p95 ms | Distinct scanouts/s |
|---|---:|---:|---:|---:|
| Dragon Ball Z | 20.86 → 21.48 | 21.64 → 22.12 | 88.38 | 11.06 |
| Naruto | 20.31 → 20.30 | 20.30 → 20.58 | 99.06 | 10.80 |
| Robot Wars | 10.00 → 10.07 | 10.08 → 10.62 | 102.13 | 10.62 |
| Vice City | 15.61 → 15.79 | 15.94 → 16.50 | 79.56 | 16.50 |
| San Andreas | 20.12 → 20.96 | 20.90 → 21.12 | 105.85 | 11.09 |
| The Simpsons | 8.60 → 8.65 | 8.64 → 8.66 | 132.34 | 8.01 |
| Tenchu | 21.21 → 21.42 | 21.54 → 21.71 | 47.37 | 21.71 |
| Fullmetal Alchemist 3 | 19.24 → 19.17 | 19.26 → 19.20 | 86.36 | 10.08 |

The short Fullmetal Alchemist 3 runs showed a small slowdown in both
comparisons. Repeating the test for 180 fields per run with the build
order reversed on the second pass gave 21.30, 21.40 and 21.42 fields/s
respectively. The apparent slowdown did not persist in the longer run.

The ten-second input scripts for both builds again matched all 4,300
reference picture and audio fingerprints, controller reads and each
final state. The Android 16 ARM64 emulator matched the Mac on all 320
short-run fields per build. The Metal compute comparison also matched all
91,041,280 pixels and every byte of GS memory for each build.

A local validation harness also ran the Vulkan bin, draw and scanout
shaders at `e112736` on Android 16 with SwiftShader. It staged the full
input before each field, then compared the entire 4 MiB GS memory and
the RGBA output against the software renderer. All eight runs matched on
the same 320 fields. Naruto had 40 deferred draws and Fullmetal
Alchemist 3 had 4,480, each over 20 fields. The other 280 fields only
exercised Vulkan scanout. SwiftShader runs on the CPU, so the validation
time does not predict mobile GPU performance.

#### Vector issue and texture filtering

At `24d4137` the EE specializes common word transfers. VU1 issues
consecutive instruction pairs while PATH1 is idle, stopping on a kick,
exception, program end or cycle limit. At `82e2def` each texture read
uses the known format for address calculation and alpha expansion.
Palette reads still see earlier framebuffer writes. At `21df2ae` VU1
converts and compares up to four lanes at once. The GS reuses color
and depth addresses through the pixel tests and masked writes.

Each comparison uses the paired 40-field M4 Pro protocol above. The
last two columns refer to `21df2ae`. The rates of shared builds differ
slightly between independent comparisons.

| Scene | `7f7c959` → `24d4137` fields/s | `24d4137` → `82e2def` fields/s | `82e2def` → `21df2ae` fields/s | p95 ms | Distinct scanouts/s |
|---|---:|---:|---:|---:|---:|
| Dragon Ball Z | 22.34 → 22.56 | 22.46 → 22.70 | 22.99 → 23.34 | 83.68 | 11.67 |
| Naruto | 20.82 → 21.26 | 21.04 → 21.06 | 21.21 → 21.75 | 93.02 | 11.42 |
| Robot Wars | 10.74 → 11.08 | 11.01 → 11.06 | 11.16 → 11.34 | 94.90 | 11.34 |
| Vice City | 16.68 → 17.11 | 16.93 → 17.05 | 17.16 → 17.72 | 74.44 | 17.72 |
| San Andreas | 21.30 → 21.80 | 21.70 → 22.24 | 22.54 → 23.74 | 91.99 | 12.47 |
| The Simpsons | 8.78 → 9.11 | 9.05 → 9.13 | 9.26 → 9.41 | 119.48 | 8.70 |
| Tenchu | 21.92 → 22.38 | 22.22 → 22.51 | 22.63 → 23.56 | 44.12 | 23.56 |
| Fullmetal Alchemist 3 | 19.40 → 19.92 | 19.76 → 19.86 | 19.97 → 21.02 | 77.81 | 11.04 |

Reusing just the color address slowed Robot Wars by 0.7% and The
Simpsons by 0.1%. Reusing both addresses and writing full words directly
improved those scenes by 0.3% and 1.2% in the same experiment. The last
comparison in the table includes the vector changes as well.

All three builds matched the reference picture and stereo fingerprints,
controller responses and final machine states over 4,300 fields. On each
build, the Android 16 emulator matched the Mac on 320 fields and Metal
matched software on 91,041,280 pixels and all 4 MiB of GS memory per field.

A separate check of the ten-second clips at `24d4137` found no samples
at either limit of the signed 16-bit range. The longest run of exact
silence lasted two stereo sample frames. In each clip the largest change
between adjacent samples occurred within a field. Robot Wars had different
left and right values in just seven of 480,000 frames. Those same seven
differences were present in the voice sums and survived both masters.
These checks cover generated samples before playback. Through `21df2ae`,
SPU2 recorded the effect sends in sound RAM but omitted the reverb return.

## Choose the content file

| Input | Use |
| --- | --- |
| `.exe` | A complete PS-X EXE with valid load addresses and payload |
| `.elf` | A standalone PS2 executable with loadable EE segments |
| `.cue` | A cue sheet with its binary tracks accessible alongside it |
| `.bin` | A complete raw data image with 2,352-byte sectors |
| `.iso` | A cooked image with 2,048-byte sectors |
| `.chd` | A standalone version 5 optical image with a supported codec |
| `.m3u` | A playlist with a relative disc path on each line |

The core inspects boot records and executable bytes to determine the machine. Keep each playlist to one console. For a playlist, use the frontend's disc controls to eject, select another disc and close the tray.

Keep all tracks of a mixed-mode game together. If a single BIN is rejected as incomplete, open the CUE sheet and check each referenced file. On mobile, grant access to the related files through the frontend. Enabling the incomplete-disc option cannot recover missing data or audio tracks.

## Core options

The frontend supplies these values when loading content. Reload after changing a value.

| Key | Default | Other values | Effect |
| --- | --- | --- | --- |
| `obelisk_no_game` | `ps1` | `ps2` | Select the console for firmware-only launch |
| `obelisk_ps2_bios` | `auto` | `strict_region`, `any_region` | Select PS2 firmware by region |
| `obelisk_ps2_deinterlace` | `auto` | `weave`, `bob` | Auto weaves full-height buffers. Bob duplicates the current field’s lines. Half-height interlaced buffers always double lines |
| `obelisk_ps1_bios` | `auto` | `sony`, `openbios` | Choose the firmware search policy |
| `obelisk_ps1_analog` | `digital` | `analog` | Set the power-on mode of a DualShock |
| `obelisk_ps1_filter` | `native` | `pixel`, `sharp`, `smooth`, `enhanced` | Filter the picture at scanout |
| `obelisk_ps1_incomplete_disc` | `disabled` | `enabled` | Allow a verified PS1 boot from certain incomplete images |
| `obelisk_ps1_trace` | `disabled` | `enabled` | Send diagnostic counters to the frontend log |

For PS1, Pixel doubles each source pixel in both directions. Sharp reconstructs diagonal edges. Smooth reduces small color steps in dithered areas. Enhanced combines Sharp and Smooth. Doubling applies to 15-bit pictures up to 512×312. Larger pictures can still use smoothing. Packed 24-bit video passes through unchanged. The filters preserve the guest drawing resolution and the 4:3 display aspect ratio.

The frontend persists memory card 1 through Libretro save RAM. Save states capture a field boundary and check the machine, disc and controller configuration on restore. Use in-game saves for long-term progress.

PS2 uses the existing filter, analog-mode and trace options. Hardware filters can double progressive sources up to 640×512. The software fallback supports nearest-neighbor doubling. PS2 save RAM contains 8 MiB of data without interleaved spare bytes. Keep it separate from PS1 saves and from raw card dumps that include spare bytes.
