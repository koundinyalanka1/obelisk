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

## Interpreting the next comparison

Record the content and firmware hashes, region, clock, feature set, input, window, observer and device. Run both build orders serially per host. Report mean, nearest-rank P95 and missed field budgets per scene. Check guest instruction/DMA counts when the scene diverges. Put trace counters, CPU time, GPU timestamps and host fence time alongside elapsed field time. Wait and GPU time can overlap. Physical qualification requires active gameplay, successful display publication, audio and sustained device conditions. [Scene coverage](ps1-25-game-replays.md) · [Qualification status](../session-handoff.md)
