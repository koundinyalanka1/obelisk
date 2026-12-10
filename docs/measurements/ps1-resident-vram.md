# PS1 VRAM residency and geometry timing

## What made the previous address-only build slower

The paired M4 Pro Metal traces in the `fa02344` report show additional submissions and longer GPU execution. Matching field durations to the same two 120-field trace windows per game gives 6,000 comparable fields per build. The earlier headline means of 5.96 and 7.43 ms used all 9,000 field calls. Each call includes the test frontend's image capture. [Per-game trace counters](ps1-address-sync-audit.csv)

| Per field, same windows | Shipped | Address-only |
|---|---:|---:|
| Draw submissions | 2.82 | 5.25 |
| All draw, fill and copy submissions | 3.32 | 5.75 |
| GPU time executing those commands | 0.509 ms | 1.293 ms |
| Host time waiting for those commands | 0.682 ms | 2.352 ms |
| Measured field time | 5.943 ms | 7.372 ms |
| Field time outside those waits | 5.261 ms | 5.021 ms |
| VRAM bytes copied to CPU | 1,243,721 | 1,609,942 |
| VRAM bytes uploaded | 15,706 | 142,214 |
| Host time copying VRAM to CPU | 0.022 ms | 0.031 ms |

The address-only renderer executed an average of 5.24 ordered lists containing 609 guest commands per field. Its actual-command path called the synchronous native `execute` at each list boundary, brought the updated texture cache back to the host and published VRAM. The ordered GPU kernels still calculated per-texel timing that the guest clock discarded. Metal returned a GPU duration for every submitted draw, fill and copy in these windows. Fence wait grew by 1.670 ms, while the remainder of the field fell by 0.240 ms. The latter includes other host and frontend work. GPU execution and CPU waiting overlap. The traces do not assign an exclusive cost to each shader pass. [Measured source patches](ps1-address-timing-trial.zip)

## Fixed guest timing

The `resident-vram` build from `17e80fc` retains the shipped texture cache and guest draw clock. A fixed 256-byte bitmap tracks 16×16-pixel tiles across the 1 MiB native framebuffer. Before CPU texture timing samples a page or palette, the core gathers dirty tiles in the intersecting region. Before a CPU image upload, it publishes remaining dirty tiles so masked writes and partially overwritten rows preserve earlier GPU pixels. VRAM reads, state serialization and requested trace snapshots also obtain current pixels. Reset and state restore discard old ownership and seed the native buffer from board memory.

Metal can retain the image across presentation. With Libretro Vulkan, the frontend can replace the graphics context during a field or sector callback. The core checkpoints remaining dirty tiles before that boundary so a replacement device can reconstruct VRAM. Both backends still use a single native draw slot with a completion fence. The copy counters measure copies to the CPU shadow, in bytes. They do not measure physical memory-bus traffic.

## Geometry-clock trial

A separate research build charges each clipped textured row according to width, primitive style, indexed/direct color and texture depth. It estimates a four-word refill for each 4, 8 or 16 covered pixels, according to depth. The clock never samples UV addresses, colors or transparency and never requests a timing result from the GPU. The existing 16-word GP0 FIFO, DMA service and interrupt scheduling consume the resulting guest ticks. The GPU maintains the actual texture cache, palette and pixels, processes issued primitives in order, and omits discarded timing reductions. Host fences remain on command-buffer reuse, read dependencies and publication. These rates are a trial model of the PS1.

A separate scalar build uses the same clock and renders into reference VRAM. Comparing its outputs with both native renderers detects errors in native pixels, cache state and command ordering even when guest execution diverges from the old clock. Comparing against shipped firmware boots separately shows how changing the model affects play. The archive contains the exact native and scalar source patches and the C observer. [Reproduce the experiment](ps1-resident-geometry-trial.zip)

## Compatibility and gameplay

Both builds cold-booted each of the 25 local discs in an Android 16 arm64 emulator (16 KiB pages, Vulkan) and an iOS 27.2 Simulator (arm64, native Metal). The tests used the operator's original firmware, disc images, input timelines and archived checkpoints. Each cold boot ran through the end of its scene. Each restored state ran 180 fields twice, once per audio callback mode. Rolling video CRC covers every field in the measured scene. The final RGB image, raw stereo PCM and serialized state use SHA-256. The cold-boot hashes describe the measured scene at the end of boot and scripted play.

The fixed-clock build matched all four archived outputs for all 25 cold boots and restored scenes on both APIs. Across both 120-field windows of each restored scene it matched the shipped ordinary and scalar instruction counts, DMA steps, exception counts, GTE wait ticks and final PC. Both trials also passed 302 synthetic native frames on each API. The portable check, Rust 1.88, cross-target checks and release benchmarks passed. The explicit resident feature passed 428 workspace tests and the all-feature build passed 446.

Nine geometry-clock cold boots ended on a different RGB image from the shipped clock. Side-by-side inspection found the same scenes in Castlevania, Crash, Digimon, Tarzan, Gran Turismo 2, Need for Speed, Nightmare Creatures II, Spider-Man and Tony Hawk. For example, the Corvette remained third on track at 61 versus 60 mph and the red Porsche remained fourth at 55 versus 53 mph. Tekken 3 ended on the same fight image in this trial. Its earlier address-only matchup remains a reproducible timing-sensitive difference with an undetermined cause. Bust-A-Groove still fades to black at character selection. Intro, splash and menu checkpoints only qualify the named screen.

Five additional checks restored the same checkpoint and compared 180 fields of neutral input against Right + Cross for 80 fields, then Right for 65 fields and release. Both native APIs reproduced both input timelines exactly. Crash moved to the right of the crates, GTA's street view changed, the Porsche turned and displayed WRONG WAY, and Tekken's fighters changed position. In Spider-Man the active input produced a bright frame and then the GAME OVER / RETRY screen by field 540. The shipped renderer and the same-clock scalar renderer reproduced the video for the entire 540-field sequence. These checks exercise input and visible outcomes at the recorded checkpoints.

The probes capture the stereo stream from the core. They can detect missing samples or a newly silent scene. They do not measure mobile audio output, underruns in RetroPal, thermals or display pacing. The results below use the C frontend on emulators and include its GPU image capture.

## Replay and field-time results

| Geometry clock against shipped | Rolling video | Final RGB image | Stereo PCM | Final state |
|---|---:|---:|---:|---:|
| Firmware | 13/25 | 16/25 | 7/25 | 0/25 |
| Archived state | 18/25 | 20/25 | 12/25 | 2/25 |

With the geometry clock fixed, both native APIs and the scalar renderer matched all four outputs for every cold boot and restored scene. All 25 retained the expected stereo frame count and the same 21 scenes produced nonzero samples. Across the cold and restored recordings, the longest consecutive digital silence in each scene grew by less than 100 ms against shipped. The replay CSV includes per-scene hashes, RMS levels and silent intervals. [Geometry replay and audio comparisons](ps1-geometry-replays.csv)

The performance pass rotated the three builds by scene and ran one replay process at a time on the M4 Pro host. Each row covers 9,000 complete field calls. P95 is the average of the 25 per-scene nearest-rank P95s. Fence, submit, copy and GPU counts use 6,000 traced fields per row. The Android emulator reported zero elapsed GPU time for timed draws, so its GPU execution column is unavailable. Wall-clock fence times come from the host timer on both platforms. [Per-game timings, counts and bytes](ps1-resident-mobile.csv)

| Platform and build | Mean field | Mean scene P95 | Submissions per field | Fence wait per field | GPU execution per field | VRAM copied to CPU per field |
|---|---:|---:|---:|---:|---:|---:|
| iOS Metal, shipped | 6.74 ms | 8.39 ms | 3.32 | 1.03 ms | 0.110 ms | 1,243,721 B |
| iOS Metal, resident | 6.71 ms | 8.44 ms | 3.38 | 1.04 ms | 0.111 ms | 25,290 B |
| iOS Metal, geometry | 10.45 ms | 13.71 ms | 5.51 | 4.31 ms | 0.152 ms | 23,969 B |
| Android Vulkan, shipped | 6.87 ms | 8.48 ms | 3.28 | 0.89 ms | Unavailable | 279,602 B |
| Android Vulkan, resident | 6.98 ms | 8.62 ms | 3.29 | 0.90 ms | Unavailable | 216,188 B |
| Android Vulkan, geometry | 9.60 ms | 12.83 ms | 5.45 | 3.74 ms | Unavailable | 216,609 B |

An earlier iOS run recorded a single 370.339-second Hercules field. Its cause is undetermined. The paired rerun is included above. A further isolated repeat gave the following maxima. For Android the repeat included every scene with a field over 100 ms in the paired run. All original paired samples stay in the table and CSV.

| Repeat, maximum field (ms) | Shipped paired / repeat | Resident paired / repeat | Geometry paired / repeat |
|---|---:|---:|---:|
| iOS, Hercules | 22.4 / 27.2 | 23.3 / 22.4 | 27.5 / 34.0 |
| Android, Crash Bandicoot | 16.4 / 16.4 | 109.9 / 16.2 | 25.5 / 24.7 |

## Single-buffer trial decision

iOS residency reduced CPU-visible VRAM copies by 98.0%. The mean field was faster in 13 of 25 scenes. The geometry trial increased mean field time by 55.0% and made zero guest-clock collections.

Android residency reduced CPU-visible VRAM copies by 22.7%. The mean field was faster in 7 of 25 scenes. The geometry trial increased mean field time by 39.9% and made zero guest-clock collections.

Keep fixed-clock residency opt-in and the geometry renderer as a research patch. RetroPal remains pinned to `d4197c9`. Eliminating texture reads for the clock is compatible with the tested rendering and gameplay. The geometry build was slower in all 25 paired scenes on each emulator. Its fence cost rose from 1.03 to 4.31 ms per field on iOS and from 0.89 to 3.74 ms on Android. The native code waits before reusing its single work buffer to submit the next ordered list. Separate per-submission command input from persistent GPU cache and VRAM before testing multiple in-flight lists. Those lists must preserve GP0 order and read-after-write dependencies. The replay, audio and native/scalar comparisons above supply the regression cases for that change.

The subsequent eight-buffer implementation passed the per-game mean field-time gate against the shipped core on both emulators. [Integrated renderer and CPU control](ps1-geometry-queue.md)
