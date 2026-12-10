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

## Reproduction

Use `d4197c9095d2121fb7516a34af766f778b4316e7` with default features as the shipped control. At `016ba48bf9bacc8e33bdd1e48ad0ac64c24f56c1`, build with default features for the shared-CPU control and with `--features geometry-timing` for the integrated renderer. Use independent Cargo target directories. The scalar and field-observer patches, base revisions and operator probe options are in the earlier experiment archive. The 25-game manifest supplies the local disc identity, firmware, start field, input timeline, checkpoint hash and any incomplete-disc opt-in. [Build instructions](../building.md) · [Observer and scalar reference](ps1-resident-geometry-trial.zip) · [Replay archive](ps1-25-game-replays.zip)

Both emulators ran on the same Apple M4 Pro. The iOS 27.2 arm64 Simulator used native Metal. The Android 16 arm64 emulator used Vulkan and a 16 KiB page size. Each paired round ran one replay process at a time, alternating the order of the builds by scene. Each build contributed 360 complete field calls per scene. Durations include the C frontend's synchronous image capture. Each P95 is the nearest-rank percentile of one scene. The platform tables average those percentiles across 25 scenes. Submission and wait counters cover the two complete 120-field trace windows per scene. Android GPU device timestamps and the older build’s fence-call counter were unavailable. Their CSV cells are empty. Neither emulator measures a phone's sustained presentation cadence, audio underruns or thermal behavior.
