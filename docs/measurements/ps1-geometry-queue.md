# PS1 draw queues, Vulkan waits and the 16 ms budget

At Obelisk `main` revision `be503a1`, Android and iOS use the geometry-clock render path in RetroPal's build recipe. Vulkan groups pending fences when the CPU needs to observe shared VRAM. The experiments below name their original controls so that old results can be reproduced. [Queue implementation](../../crates/gpu-hal/src/vulkan/ps1.rs) · [Core feature definitions](../../crates/obelisk-core-psx/Cargo.toml)

## From one buffer to eight

The integrated renderer rotates eight draw buffers and retains VRAM, texels and palette state. The CPU decodes GP0 and derives guest duration from geometry. Ordered batches preserve cache transitions and rendering hazards. The work also included changes in the shared CPU and DMA paths. Against `d4197c9`, the integrated build lowered the mean in all 25 scenes on both mobile emulators in two orders. The same-revision control showed the shared CPU and device changes explained nearly all the average Android gain in that run. The native path benefited Metal more in this comparison. [Field times](ps1-geometry-field-times.zip) · [Control and attribution rows](ps1-geometry-queue.csv) · [Clock-specific references](ps1-geometry-replays.csv)

Cache clears had previously cut batches short even where guest order could be represented inside a batch. At `faeed65`, the reverse-order Crash run on the host-backed Android emulator fell from 15.71 to 4.55 draw/fill/copy submissions per field against its previous control. Mean fell from 6.54 to 5.43 ms, P95 from 10.91 to 7.43 ms. Across both orders, the largest individual scene P95 at this revision was 11.41433 ms on the Android emulator and 9.98 ms on iOS Simulator. [All cache-clear runs](ps1-cache-clear-batches.csv)

## Vulkan fence waits after draw batching

The Android 16 arm64 host-backed emulator ran the same archived state and inputs for each of 25 scenes. Each mean covers 360 calls including readback. Grouping shared-observation waits kept draw/fill/copy submissions at 5.12 per field and reduced host draw-fence calls from 5.12 to 1.42. Reusing an individual slot still waits on that slot. Opposite process orders exposed different game-level outcomes. [Per-game results](ps1-vulkan-fence-groups.csv)

| Order | Mean, faeed65 → grouped (ms) | Average scene P95 (ms) | Scenes with shorter mean |
|---|---:|---:|---:|
| First | 5.056 → 4.939 | 6.278 → 6.113 | 24/25 |
| Reverse | 5.026 → 4.997 | 6.275 → 6.265 | 20/25 |

GTA went from 3.493 to 3.447 ms in the first order and 3.358 to 4.344 ms in reverse. The largest grouped scene P95 across the 50 recorded rows was 11.0205 ms. Restored video, image, PCM and state matched for all scenes in both orders. The historical grouped-wait cold-boot check stopped after 16 of 25. The grouped change is Vulkan-specific. The earlier iOS timing series measures the Metal path. [Grouped waits](ps1-vulkan-fence-groups.csv) · [Apple and Android control timings](ps1-cache-clear-batches.csv)

### GTA fence comparison on Linux

Restore the USA city-street scene at field 3600 with the private CUE, all eleven tracks and SCPH-5501 v3.0A. Use the same VFS, controller timeline, state SHA-256 and geometry build feature for both revisions. Replay fields 3600–3779 twice and verify video CRC32 `90d46f6a`, final PPM, PCM and ending state. Crash supplies a second scene at N. Sanity Beach with CRC32 `1aa455fd`. [Scene inputs](ps1-25-game-replays.zip) · [Expected outputs](ps1-gte-dma-replays.csv)

Six untraced GTA pairs on x86-64 Linux/Mesa Lavapipe split evenly in direction. The median within-pair increase for grouped waits was 0.10 ms. A prototype waiting on only the newest pending fence improved GTA by 0.17 ms against grouped waits and cost 0.08 ms in Crash across two pairs. All 48 measured processes reproduced the scene outputs. The Android reverse-order regression therefore has no consistent Linux equivalent. [Runs, field samples and prototype](ps1-gta-linux-fences.zip)

### Cache work in untextured draw batches

A trial skips cache preparation and finalization only when a batch has no texel samples, palette transitions or cache clears. Eligibility follows the commands. Coverage ranged from 282 batches in Gran Turismo 2 and 184 in GTA to zero in three other scenes. All 25 Linux restored outputs matched. The archive contains the patch, counters and timings. [Untextured trial](ps1-mobile-untextured-trial.zip)

### Android virtual-device checks

Two API 35 x86_64 AVDs used 720 × 1280 displays, with 2 vCPUs/4 GiB and 4 vCPUs/6 GiB. This cloud host used QEMU software CPU emulation and SwiftShader. Both profiles passed the eight-field Crash correctness check. Keep their timings separate from the M4 Pro host-backed Android emulator, an iOS Simulator and a paced physical phone. The archive includes configuration, startup state, measurements and additional input routes. Harry Potter remained at its language selector in the tested extended routes. [AVD measurements](ps1-mobile-untextured-trial.zip)

### Counted RAM polling loops

The experimental interpreter folds complete iterations of a recognized counted RAM loop. Its guards cover instructions, the changing counter, branch outcomes, pipeline state and the next device deadline. Fourteen archived scenes used the shortcut. All 25 reproduced the Linux reference outputs. GTA on the four-core AVD improved from 143.03 to 100.36 ms in one pair and 106.00 to 71.82 ms in the reverse pair. The Tekken 3 fight did not use the shortcut. [CPU patch, coverage and GPU pass profile](ps1-counted-ram-loops.zip)

### Packed VRAM words in the ordered shade pass

The `107e197` experiment shades up to two covered 16-bit pixels from one local 32-bit destination word and writes it once. Its eligibility depends on raster work. All 25 restored Linux outputs matched. In the first Linux pairs, 11 of 25 means improved. Eight means and three P95s met 16.00 ms, compared with eight and four for the control. On the cloud Android AVD, the median paired-build means went from 268.12 to 240.48 ms for Tekken 3 and from 239.39 to 269.64 ms for Spider-Man. The results do not justify a single performance claim across games. The patch is separate from the selected mobile commit. [Raw fields, output checks, variants and patch](ps1-packed-pixel-pairs.zip)

## Cloud comparison on the shared development source

The stable-only comparison uses Rust 1.100.1. All five builds start at Obelisk `0b509d5` and use the same guest geometry clock. The control runs the standard interpreter. The counted variant folds complete RAM loop iterations before the next device deadline. Each shader variant starts with that counted interpreter and changes one operation in the ordered texture-cache path.

| Build | Change under test |
|---|---|
| Stock | Mobile geometry and standard R3000A interpreter |
| Counted | Summarize a loop only when its guest instructions prove a fixed RAM address, a unit counter change, stable register state and a safe branch limit |
| Direct writeback | Reload a sampled cache line from VRAM when no draw in the batch can overwrite its source |
| Direct read | Read incoming texture-cache entries from their persistent buffer during the prefix dispatch |
| Line reduction | Combine adjacent samples for the same cache line before updating the first missed and last sampled positions |

The operator restores a checksum-verified state and applies the same controller timeline in two 180-field audio callback passes. It checks all 360 Vulkan frames, rolling video CRC32, the final RGB image, complete PCM and the ending state. The timed call includes synchronous image readback and one context recreation per process. Twelve games use later checkpoints than the original corpus. The later routes include a FIFA match, a Tarzan level and arcade combat in Marvel vs. Capcom. Harry Potter is at language selection. [Per-disc scene descriptions](ps1-25-game-replays.md) · [Counted-loop implementation](../../crates/cpu-r3000a/src/counted_loop.rs)

### Linux software Vulkan

Each build ran twice on each scene. The first build rotated by title and the second order reversed the first. All 250 processes and 90,000 field samples passed the video, audio, image and state checks. The table gives the equal-weight average of the 25 scene means and scene P95s. The last two columns require a scene to pass in both orders. [Per-process and per-field data](ps1-cloud-field-budget.zip)

| Build | Mean (ms) | P95 (ms) | Scenes with mean ≤16 ms | Scenes with P95 ≤16 ms |
|---|---:|---:|---:|---:|
| Stock | 18.02 | 29.84 | 10/25 | 1/25 |
| Counted | 18.04 | 30.46 | 10/25 | 2/25 |
| Counted with direct writeback | 16.88 | 28.12 | 13/25 | 2/25 |
| Counted with direct read | 16.93 | 27.77 | 9/25 | 2/25 |
| Counted with line reduction | 16.52 | 27.19 | 12/25 | 3/25 |

Against the counted build, line reduction lowered mean field time in both orders for ten scenes and raised it in both for four. The other eleven changed direction between runs. Across the two GTA runs its mean was 7.72 ms and average P95 was 12.12 ms. Tekken 3 averaged 21.76 and 30.50 ms respectively. A more favorable average across games still leaves most scenes over budget at P95. [Individual results and GPU patches](ps1-cloud-field-budget.zip)

### Android software virtual devices

The two Android 15 AVDs ran serially with QEMU software CPU emulation and SwiftShader. Each ran stock and counted once per scene and alternated the first build by title. There were 9,000 field calls per build and profile. Neither build met the 16 ms mean or P95 target in any of the 25 scenes on either profile. All four outputs matched the references in all 100 processes. [Per-title Android results](ps1-cloud-android-25.csv) · [Raw fields and configurations](ps1-cloud-field-budget.zip)

| Profile | Build | Average scene mean (ms) | Average scene P95 (ms) | Fields over 16 ms |
|---|---|---:|---:|---:|
| 2 vCPUs, 4 GiB | Stock | 168.18 | 266.70 | 8,988/9,000 |
| 2 vCPUs, 4 GiB | Counted | 160.02 | 283.98 | 8,986/9,000 |
| 4 vCPUs, 6 GiB | Stock | 171.19 | 283.74 | 8,997/9,000 |
| 4 vCPUs, 6 GiB | Counted | 164.35 | 298.46 | 8,999/9,000 |

Counted loops lowered the mean on both profiles in eleven scenes. P95 fell on both in seven, rose on both in nine and changed direction between profiles in nine. The FIFA 98 match had a higher counted P95 on both. In GTA, counted loops lowered the mean and raised P95 on both. [Individual scene rows](ps1-cloud-android-25.csv)

The focused Android series ran all five builds twice on GTA and Tekken 3, reversing the order on each profile. In four-core GTA, direct writeback lowered P95 from 260.33 to 113.72 ms and from 166.18 to 82.18 ms against counted loops alone. On two cores the GTA P95 rose from 93.47 to 95.26 ms in the first order and fell from 122.03 to 113.17 ms in reverse. In four-core Tekken, line reduction averaged 387.62 ms P95 against 369.12 ms for counted. On two cores the same change lowered Tekken's average P95 from 316.62 to 277.20 ms. All 14,400 focused Android field calls exceeded 16 ms. The mobile recipes select the stock geometry path. [Raw field calls and experimental patches](ps1-cloud-field-budget.zip)

### Queued Metal prototype

RetroPal's experimental Metal handoff supports two submissions in flight. Obelisk snapshots 1 MiB of VRAM before the guest can modify it. The host publishes completed output and discards stale completions after lifecycle changes. Linux tests exercised the native callback contract and Swift completion bookkeeping. Both arm64 iOS Rust targets type-checked. Apple SDK linking, GPU execution and the cost of the snapshot on an iPhone require an Apple runner. [Prototype, tests and exact qualifications](ps1-cloud-field-budget.zip)

## Interpreting the next comparison

Record the content and firmware hashes, region, clock, feature set, input, window, observer and device. Run both build orders serially per host. Report mean, nearest-rank P95 and missed field budgets per scene. Check guest instruction/DMA counts when the scene diverges. Put trace counters, CPU time, GPU timestamps and host fence time alongside elapsed field time. Wait and GPU time can overlap. Physical qualification requires active gameplay, successful display publication, audio and sustained device conditions. [Scene coverage](ps1-25-game-replays.md) · [Qualification status](../session-handoff.md)
