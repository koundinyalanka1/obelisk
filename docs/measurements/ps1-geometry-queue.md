# PS1 GPU-resident texture drawing on Android and iOS

Obelisk `016ba48` completed each of the 25 archived PS1 scenes in less mean field time than the previous RetroPal pin `d4197c9` on both emulators in two paired runs. Every native replay matched the scalar geometry-clock renderer on all four outputs. The benchmarks include the shared CPU and DMA improvements in the same release. [Per-scene timings and hardware counters](ps1-geometry-queue.csv) · [Individual field durations](ps1-geometry-field-times.zip)

| Platform | Round | Shipped mean | New mean | Shipped mean scene P95 | New mean scene P95 | Scenes with lower mean |
|---|---|---:|---:|---:|---:|---:|
| iOS Metal | 1 | 6.69 ms | 4.43 ms | 8.51 ms | 5.83 ms | 25/25 |
| iOS Metal | 2 | 6.62 ms | 4.34 ms | 8.14 ms | 5.41 ms | 25/25 |
| Android Vulkan | 1 | 7.01 ms | 5.27 ms | 9.10 ms | 7.20 ms | 25/25 |
| Android Vulkan | 2 | 6.79 ms | 5.10 ms | 8.38 ms | 6.40 ms | 25/25 |

Marvel vs. Capcom had the smallest mean improvement on Metal, 9.3% and 8.2%. Mortal Kombat: Special Forces had the smallest on Vulkan, 4.7% in each round. Crash Bandicoot's Android P95 rose 0.19 ms and 0.17 ms. Need for Speed's Android P95 rose 9.81 ms in the first round and fell in the second. Digimon World's P95 rose 0.05 ms on iOS in the first round and 0.02 ms on Android in the second. The CSV retains these scene percentiles and the field-time archive retains every individual sample.

## Where the time went

The single-work-buffer experiment repeatedly waited for the GPU before reusing its command inputs. Both backends now rotate eight native draw buffers. VRAM, the texel cache and the palette persist between draws. Ordered batches track cache slots touched by consecutive samples, record palette transitions and preserve read-after-write dependencies. A serial GPU path handles overlapping reads and writes. The CPU still parses GP0 and sets up spans. It charges guest draw time from span width, texture depth and primitive type without sampling a texel or waiting for a timing result. The GPU handles color, masks, transparency and blending. Guest VRAM reads, CPU uploads, state saves and native context boundaries still require synchronization. Vulkan checkpoints dirty VRAM at the frontend boundary for context loss. [Earlier single-buffer measurements](ps1-resident-vram.md)

The shared R3000A executor also reduces retirement overhead, handles subword and unaligned RAM accesses directly, and batches reads that remain stable until the next board event. The DMA controller caches channel priorities. These changes also benefit scenes with little texture work. They use the existing device deadlines and guest exception and load-delay rules.

## CPU and renderer contributions

A third run included the default renderer at the new source revision. Within each scene the process order alternated between integrated/control/shipped and its reverse. The control reproduced all four shipped outputs for every restored scene on both platforms. The integrated renderer again reproduced the geometry-clock reference, with lower mean and P95 than shipped in all 25 scenes on both platforms.

| Mean field, same run | Shipped | New shared CPU and devices, default renderer | Integrated GPU renderer and geometry clock | Integrated faster than default at new revision |
|---|---:|---:|---:|---:|
| iOS Metal | 6.716 ms | 4.946 ms | 4.407 ms | 24/25 |
| Android Vulkan | 6.878 ms | 5.152 ms | 5.148 ms | 15/25 |

On Metal, switching the renderer and guest clock at the new revision saved another 0.539 ms on average. Digimon World took 5.5% longer against this control. On Vulkan the two means were within 0.004 ms. The integrated path took 19.4% longer than the new default renderer in the Spider-Man checkpoint, its largest relative loss. The shared CPU and device changes explain essentially all of the Android average improvement against shipped. The comparison includes any changes in guest work caused by the geometry clock.

The integrated renderer submitted 6.52 draw/fill/copy batches per field on Metal and 6.45 on Vulkan. Shipped submitted 3.32 and 3.28 respectively. Despite the extra submissions, host fence time went from 1.025 to 0.761 ms on Metal and from 0.895 to 0.902 ms on Vulkan. VRAM downloads fell from 1,243,721 to 23,969 bytes per field on Metal and from 279,602 to 216,609 on Vulkan. All seven trace counters for guest timing collection remained zero across the integrated replays. The remaining host waits cover actual GPU resource reuse, transfers and observation.

## Compatibility

The core booted the local firmware and discs through 120,340 fields **on each backend**. It also restored each archived checkpoint and ran the same 180 input fields twice, once in each audio callback mode. The rolling video CRC, final RGB image, stereo PCM and serialized state matched the same-clock scalar reference in all 25 cold-boot scenes and all 25 restored scenes on each backend. The full native C conformance probe checked 302 synthetic frames per backend. The all-feature workspace ran 447 passing tests. The release also passed the portable, Rust 1.88, cross-target and benchmark stages.

The new primitive-cost model changes the guest clock. Compared with the old clock, the archived geometry reference produced identical final cold-boot images in 16 of 25 games and identical final restored images in 20 of 25. The earlier side-by-side comparison records the scenes that differed. Bust-A-Groove still fades to black at character selection. The complete per-title records name the screen that was tested. [Scene descriptions, hashes and audio comparisons](ps1-geometry-replays.csv) · [Changed scenes and input checks](ps1-resident-vram.md#compatibility-and-gameplay)

## Batching across guest texture cache clears

On 10 December 2026, the Android trace for Crash Bandicoot at N. Sanity Beach recorded 4,094 rejected appends due to cache-tag aliasing and 246 due to the pixel limit over two 180-field replays. The guest had already cleared the texture cache when it switched between 4-bit and higher-depth textures. Obelisk still compared the new format against tags from before the clear, ending a batch whose commands could safely execute together.

Core `faeed65` forgets the earlier tag columns when the ordered list accepts a clear. Within each interval it retains the format-alias check. Earlier writes to VRAM remain visible hazards across the entire list, including writes to a later draw’s palette. This changes native submission boundaries and preserves the guest clock. A regression covers both kinds of clear, a genuine alias within the new interval and a subsequent palette read from an earlier destination. [Regression test](../../crates/gpu-hal/src/raster/ordered.rs)

The Android 16 arm64 emulator and iOS 27.2 arm64 Simulator ran on the same M4 Pro. Two paired rounds alternated the three builds by scene and reversed the order in the second round. Each mean and nearest-rank P95 includes 360 measured fields and the test frontend’s readback. Submission counts cover the two complete 120-field trace windows. The table compares the previous RetroPal core `ad8b9ff` with the cache batching change in the reverse-order round. [Both rounds, including the older baseline and per-game fence times](ps1-cache-clear-batches.csv)

| Scene and backend | Submissions per field | Mean field | P95 field |
|---|---:|---:|---:|
| Crash Bandicoot · Android Vulkan | 15.71 → 4.55 | 6.54 → 5.43 ms | 10.91 → 7.43 ms |
| Crash Bandicoot · iOS Metal | 15.88 → 4.60 | 5.05 → 4.91 ms | 7.66 → 6.89 ms |
| Spider-Man · Android Vulkan | 16.81 → 7.90 | 7.11 → 5.95 ms | 10.18 → 8.39 ms |
| Mortal Kombat · Android Vulkan | 11.70 → 4.82 | 6.30 → 5.51 ms | 6.94 → 6.33 ms |

Nine scenes issued fewer submissions on each backend. Across all 25 scenes, mean field time on Android fell from 5.15 to 5.02 ms in the first round and from 5.19 to 5.03 ms in the reverse round. On iOS it went from 4.43 to 4.45 ms and from 4.40 to 4.36 ms. Harry Potter’s first-round P95 rose above both controls on both backends. Its submission count stayed constant, and in the reverse round its P95 was lower than the pre-residency baseline on both. All 25 means beat the pre-residency baseline `d4197c9` in both orders on each platform.

All 25 cold boots reached their archived scenes. Rolling video over the measured window, final image, stereo PCM and ending state matched the scalar renderer at the same guest clock in every cold and restored replay on both backends. The portable, Rust 1.88, cross-target and benchmark stages passed. Both emulator C probes checked 302 native PS1 frames. The packaged Android arm64 library and iOS simulator framework repeated all 25 restored scenes with matching output. These runs qualify the archived portions of each game. Physical-phone pacing and thermals require separate measurements. [Scenes and scalar reference hashes](ps1-gte-dma-replays.csv)

A separate shader trial read incoming texels directly from their GPU cache storage, removing the per-batch copy into GPU scratch memory. All nine scenes matched the reference, but every Android scene had a higher mean field time in both orders. Across those nine the increases were 0.31 ms and 0.09 ms. The iOS means changed by −0.01 ms and +0.02 ms. The released shader retains the scratch copy.

## Vulkan fence waits after draw batching

**Release status.** RetroPal ships the cache-clear batching change in Obelisk `faeed65` on Android and iOS. On Obelisk `main`, the Vulkan renderer groups the fences of pending draw buffers into one wait when the CPU needs to observe all GPU writes. Reusing one staging buffer waits only for that buffer. This is the normal Vulkan path at this revision. RetroPal’s package manifest still selects `faeed65`. [Shipped RetroPal revision](https://github.com/koundinyalanka1/yage/commit/648e14c979c8f6ed857d7c77b50aa62f16c5bd91)

Two 25-scene rounds compared the prototype, the shipped core and the pre-residency baseline `d4197c9` on the Android 16 arm64 emulator. Each scene used the same archived state and inputs for 360 measured fields. Both orders averaged 5.12 draw, fill and copy submissions per field on the shipped core and the prototype. Grouping the waits reduced host draw-fence calls from 5.12 to 1.42 per field in both rounds. The P95 column below averages the 25 individual scene P95s. [Per-game measurements in both orders](ps1-vulkan-fence-groups.csv)

| Run order | Mean field, shipped → prototype | Mean scene P95 | Host draw-fence time per field | Scenes with a lower mean than shipped |
|---|---:|---:|---:|---:|
| First | 5.056 → 4.939 ms | 6.278 → 6.113 ms | 0.860 → 0.761 ms | 24/25 |
| Reverse | 5.026 → 4.997 ms | 6.275 → 6.265 ms | 0.863 → 0.772 ms | 20/25 |

Against `d4197c9`, the prototype improved 25 of 25 means in the first round and 24 of 25 in reverse order. In the reverse run, GTA averaged 4.34 ms with grouped waits, 3.36 ms on the shipped core and 4.02 ms on the older baseline. Harry Potter rose from 4.60 to 5.06 ms against the shipped core. Tekken 3 rose from 7.88 to 8.84 ms, including one 394.19 ms field. The cause of these variations is unresolved.

The prototype matched reference rolling video, final image, stereo PCM and ending state in all 25 restored scenes in both orders. Sixteen of 25 cold boots had also reached their checkpoints and matched when testing stopped. The synthetic probe checked 302 PS1 frames on the Android emulator and on desktop Vulkan with the Khronos validation layer enabled. The portable, Rust 1.88, cross-target and benchmark stages passed. The shipped revision’s complete Android and iOS results are recorded above.

## Reproduction

Use `d4197c9095d2121fb7516a34af766f778b4316e7` with default features as the shipped control. At `016ba48bf9bacc8e33bdd1e48ad0ac64c24f56c1`, build with default features for the shared-CPU control and with `--features geometry-timing` for the integrated renderer. Use independent Cargo target directories. The scalar and field-observer patches, base revisions and operator probe options are in the earlier experiment archive. The 25-game manifest supplies the local disc identity, firmware, start field, input timeline, checkpoint hash and any incomplete-disc opt-in. [Build instructions](../building.md) · [Observer and scalar reference](ps1-resident-geometry-trial.zip) · [Replay archive](ps1-25-game-replays.zip)

Both emulators ran on the same Apple M4 Pro. The iOS 27.2 arm64 Simulator used native Metal. The Android 16 arm64 emulator used Vulkan and a 16 KiB page size. Each paired round ran one replay process at a time, alternating the order of the builds by scene. Each build contributed 360 complete field calls per scene. Durations include the C frontend's synchronous image capture. Each P95 is the nearest-rank percentile of one scene. The platform tables average those percentiles across 25 scenes. Submission and wait counters cover the two complete 120-field trace windows per scene. Android GPU device timestamps and the older build’s fence-call counter were unavailable. Their CSV cells are empty. Neither emulator measures a phone's sustained presentation cadence, audio underruns or thermal behavior.
