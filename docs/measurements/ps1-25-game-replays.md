# The 25 PS1 replay scenes

Each row is a reproducible interval in one disc. For example, Crash is already on N. Sanity Beach, GTA has a car on a city street, and Harry Potter is still at language selection. This distinction matters when using the corpus to evaluate a gameplay target. [Original scene manifest and field data](ps1-25-game-replays.zip)

## What the observer verifies

A cold boot runs the specified firmware and absolute controller timeline to the starting field. A replay restores that state and executes 180 fields twice, once per Libretro audio callback mode. Compare the rolling CRC32 over every video field, SHA-256 of the final PPM, complete stereo PCM and ending serialized state. Match the oracle to the guest clock and scheduler revision. The original manifest supplies the inputs and checkpoint identities. The later GTE/DMA table supplies updated expected output for that scheduler. Keep media, original states and firmware local. [Original archive](ps1-25-game-replays.zip) · [Updated hashes](ps1-gte-dma-replays.csv) · [Replay driver](../../tests/bench-suite/ps1_retail_replays.py)

| Disc | Recorded scene | First field | Firmware |
|---|---|---:|---|
| Bust-A-Groove | Character selection fades to black | 3950 | OpenBIOS |
| Castlevania - Symphony of the Night (USA) | Richter on the castle stairs | 4450 | SCPH-5501 |
| Contra - Legacy Of War | Top-down combat | 4800 | SCPH-5501 |
| Crash Bandicoot 1 | N. Sanity Beach | 3600 | SCPH-5501 |
| Digimon World (USA) | Jijimon dialogue | 4600 | SCPH-5501 |
| Disney's Hercules Action Game (USA) (Rerelease) | Pause menu over level | 7200 | SCPH-5501 |
| Disney's Tarzan (USA) | Pause menu over level | 7200 | SCPH-5501 |
| Doom | Paused first-person level | 3200 | SCPH-5501 |
| Dragon Ball Z - The Legend | Episode story text | 4770 | OpenBIOS |
| FIFA 98 - Road to World Cup | Controller/team menu | 3600 | SCPH-5501 |
| Gran Turismo 2 (USA) (Arcade Mode) (Rev 1) | Corvette on track | 5370 | SCPH-5501 |
| Grand Theft Auto (USA) | Car on city street | 3600 | SCPH-5501 |
| Harry Potter and the Sorcerer's Stone (USA) (En,Fr,Es) | Language selection | 7100 | SCPH-5501 |
| Marvel vs. Capcom - Clash of Super Heroes (USA) | Intro graphic | 4660 | SCPH-5501 |
| Metal Gear Solid - VR Missions | Paused VR mission | 4730 | SCPH-5501 |
| Metal Slug X (USA) | Mission on foot | 3280 | SCPH-5501 |
| Mortal Kombat - Special Forces | Prison yard | 3650 | SCPH-5501 |
| NBA Fastbreak '98 (Europe) | Midway licensing splash | 3490 | OpenBIOS |
| Need For Speed 5 - Porsche Unleashed | Porsche on track | 4950 | SCPH-5501 |
| Nightmare Creatures 2 | Street level | 3770 | SCPH-5501 |
| One Piece - Grand Battle 1 | Character selection | 3000 | OpenBIOS |
| Resident Evil 2 - Dual Shock Ver. (USA) (Disc 1) | Raccoon City street | 7100 | SCPH-5501 |
| Spider-Man (USA) | Rooftop | 5450 | SCPH-5501 |
| Tekken 3 (USA) | Arcade fight | 3720 | SCPH-5501 |
| Tony Hawk's Pro Skater 2 (USA) | Skater on ramp | 4600 | SCPH-5501 |

Strict mode accepted 23 images. Contra and Doom required an explicit incomplete-disc opt-in after strict rejection before execution. The four OpenBIOS runs used the recognized RetroPal image. Several windows contain silence appropriate to the scene. Byte comparisons still include the entire audio window. [Firmware rules](../firmware.md) · [Scene checksums](ps1-25-game-replays.zip)

## GPU-owned texture timing

In the exact GPU timing trials, the GPU returned texture-cache and transparency-dependent costs to the guest scheduler. Frequent receipt collection increased host waits even where native APIs agreed on output. The original timing CSV identifies the firmware and host results per scene. Later designs deferred receipts, kept VRAM resident and then adopted a geometry-based clock with an independent scalar comparison. Each is a different experiment. [Eager timing data](ps1-native-texture-timing.csv) · [Deferred timing](ps1-deferred-texture-timing.md) · [VRAM residency](ps1-resident-vram.md)

## Stage 1 controller and geometry fixes

The archived Bust-A-Groove window ends at a fade. A separate PAL OpenBIOS route continued into scored play. GTE result timing and DMA bus grants between empty linked-list nodes affected projected dancers and SIO0 pad transfers. With the corrections, Android Vulkan and iOS Simulator Metal reached an animated Stage 1. With neutral input the full song reached “You Lose”. Timed input scored a three-move combo. Use the original timeline through `4206:0` and append the events below for the scored capture at field 5426. [GTE and DMA regression data](ps1-gte-dma-replays.csv) · [Controller timelines](ps1-25-game-replays.zip)

```text
5230:100,5233:0,5315:1,5318:0,5343:80,5348:0,5404:1,5408:0
```

## Physical Android evidence

A Nothing Phone (2), model AIN065 with Adreno 730, ran RetroPal 25.0.0+25 and Obelisk `d4197c9` using OpenBIOS. These six traced sessions include boot and menus. Rate is successful frame publications divided by observed wall time. These specific measurements are preserved here because the historical handset log was summarized in the project record. [Original handset receipt](https://github.com/koundinyalanka1/obelisk/blob/be503a136c535e383efc17cdade0ded4cfb9fe55/docs/measurements/ps1-25-game-replays.md#nothing-phone-2-vulkan-playtest)

| Game | Seconds | Core fields/s | Published frames/s | Readback bytes saved | Missing audio frames |
|---|---:|---:|---:|---:|---:|
| Tekken 3 | 213 | 47.2 | 47.0 | 92.3% | 17,576 |
| Spider-Man | 491 | 53.5 | 51.2 | 73.5% | 210,084 |
| Need for Speed | 205 | 46.4 | 46.2 | 81.0% | 5,387 |
| Hercules | 382 | 47.2 | 46.1 | 78.7% | 37,676 |
| Harry Potter | 42 | 49.8 | 47.4 | 69.1% | 36,886 |
| Marvel vs. Capcom | 169 | 56.4 | 53.8 | 77.1% | 13,909 |

Across 75,360 fields the native wait averaged 2.24 ms, and the CPU copy averaged 0.21 ms per field. Peak process RSS was 386.7 MiB. A separate physical-device correctness pass exposed a 16-bit truncation in shader byte addressing on Adreno. A corrected run reproduced all 25 checkpoints on the handset and both simulators. Need for Speed's Porsche and HUD rendered correctly. A 25-disc sustained gameplay result on mid-tier Android and iPhone at the current pin remains open. [Physical graphics receipt](https://github.com/koundinyalanka1/obelisk/blob/be503a136c535e383efc17cdade0ded4cfb9fe55/docs/measurements/ps1-25-game-replays.md#physical-android-graphics-qualification)

## Other datasets

The scheduler series compares ordinary instruction batches and event deadlines. The RAM-width archive counts byte and halfword operations. The R3000A block archive contains field observations and its instrumentation patch. Use workload counters for attribution and uninstrumented paired runs for elapsed time. [Scheduler replays](ps1-scheduler-replays.csv) · [RAM widths](ps1-ram-widths.zip) · [R3000A blocks](r3000a-blocks-f996378.zip)
