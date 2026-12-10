# PS1 retail replays on Android Vulkan and iOS Metal

On 9 December 2026, all 25 local discs completed the selected 180-field replay twice per build and platform. Twenty-three discs loaded with strict checks. Contra and Doom each refused at field zero in strict mode and loaded with the incomplete-disc option. The games ran on an Android 16 arm64 emulator with host-backed Vulkan and an arm64 iPhone Duo simulator with native Metal, both on the same Apple M4 Pro.

The field-by-field video checksum, final RGB image, entire stereo stream and serialized state matched across both platforms and all three core builds. Several checkpoints show menus. The Bust-A-Groove stage failure reported in this run was subsequently fixed. [Stage test](#stage-1-controller-and-geometry-fixes) Mean and P95 time each call to `retro_run`, including the test frontend's GPU readback. Comparisons alternate build order. These measurements cover unpaced emulator runs. [Input timelines, checkpoint hashes, per-field timings, P95s, copy counts and test observer](ps1-25-game-replays.zip)

## GPU-owned texture timing

The experimental `gpu-timing` build has the GPU sample the PS1 texture cache, load indexed palettes, resolve transparency, shade and blend pixels, and calculate each textured draw's variable guest duration. The CPU still emulates the R3000A and GTE, decodes GP0 commands into spans, and schedules the guest FIFO, DMA and interrupts. The guest clock uses the emulated cache and transparency costs regardless of how long the host GPU takes. [Build and trace instructions](../building.md#experimental-ps1-gpu-texture-timing)

The DMA preview reads up to 384 future words, spanning at most 96 list headers. The native queue batches independent texture reads, tracks each cache slot in guest order, and returns one cost per primitive. Every actual DMA word still passes through the guest FIFO at its scheduled time. Before consuming a result, the core checks the command parameters and spans against what the guest submitted. On a mismatch it replays the confirmed prefix against the original cache and VRAM. Draws that write their own texture source use an ordered GPU shader. A recreated context uploads canonical VRAM before speculative results can become visible. A regression test changes the destination of a predicted draw after DMA lookahead.

### Test coverage

The host is an Apple M4 Pro running native Metal and the desktop SwiftShader Vulkan driver. The test frontend reads presented pixels on every field. An independent cold boot from firmware runs the archived controller inputs to each game's starting field. Its serialized state must match the existing SHA-256. The observer also records a cumulative CRC32 for boot video and a 64-bit FNV-1a signature for boot audio. Each backend then runs the next 180 fields twice. Both replays must match the archived sequence of frames, final image, complete stereo PCM and end state. The C frontend compares replay RAM, memory cards and both audio callback styles. The local set contains 11 CHDs and 14 CUE/BIN images. Contra and Doom each require the explicit incomplete-disc option after the standard load refuses the image.

With automatic firmware selection, 21 games used the SCPH-5501. Bust-A-Groove, Dragon Ball Z, NBA Fastbreak and One Piece used RetroPal's OpenBIOS. The final captures show a car on a GTA street, Spider-Man in red and blue on the rooftop, and the Porsche on track in Need for Speed. Doom's pause screen, Dragon Ball Z's story text, the Marvel vs. Capcom intro and NBA Fastbreak's licensing screen each produced 180 fields of silent PCM matching the archive. Twenty-one scenes produced nonzero stereo samples.

On 10 December 2026, all 25 cold-boot states on each backend matched the archive. The entire cold-boot video and audio signatures also matched between backends for all 25 games. Each backend ran 115,840 fields from boot and another 9,000 fields in the repeated checkpoint runs, for 249,680 fields in total. Both scene replays matched for all 25 games. The default build with the feature disabled also reproduced all 25 checkpoints twice on each backend. These scripts include pause screens, menus and licensing screens alongside active gameplay.

Bust-A-Groove's final checkpoint image is black at field 4,129. Extending the replay on both backends produced the archived stage matchup at field 4,249, with 77,339 nonblack pixels. With no further input after the transition, both backends also reproduced the existing video checksum through field 4,999 (`fdaefdd0`). The later Stage 1 test extends this checkpoint through scored play. [Bust-A-Groove findings](#stage-1-controller-and-geometry-fixes)

The synthetic native C probe checked 302 frames on each backend, including stale texture lines, indexed palette switches, feedback, mask bits, GPU readback and reset. The desktop Vulkan probe also passed with the Khronos validation layer enabled. All generated shader modules passed `spirv-val --target-env vulkan1.1`. The ARM64 iOS and Android release libraries linked with the experimental feature enabled. The qualification used desktop hardware and drivers.

### Field times and release decision

The unpaced timing pass rebuilds RetroPal's pinned Obelisk revision `d4197c9` and compares it with `gpu-timing`. Both use the same state, input timeline, test frontend and firmware. One process runs at a time, with tracing off and build order alternating between discs. The mean and nearest-rank P95 use 360 calls to `retro_run` per scene and build, including the test frontend's GPU readback. Each timed run also verifies the archived checksums. Desktop SwiftShader exercises the Vulkan implementation in software. Native Metal exercises the Apple M4 Pro GPU. Neither measures mobile presentation cadence.

All 25 scenes took longer with GPU-owned timing on each backend. The median increase in *mean field time* across scenes was 47.2% on Metal and 157.2% on desktop Vulkan. The median increases in P95 field time were 61.4% and 209.0%, respectively. RetroPal stays on its pinned release. [Per-game results, firmware, scene coverage, checksums and field times](ps1-native-texture-timing.csv)

| Scene on native Metal | Shipped mean (ms) | GPU timing mean (ms) | Shipped P95 (ms) | GPU timing P95 (ms) |
|---|---:|---:|---:|---:|
| Crash Bandicoot, N. Sanity Beach | 6.37 | 11.62 | 8.55 | 17.41 |
| Need for Speed, Porsche on track | 10.93 | 20.45 | 12.41 | 23.70 |
| Nightmare Creatures II, street | 9.92 | 16.67 | 11.03 | 18.46 |
| Spider-Man, rooftop | 6.87 | 11.01 | 10.62 | 16.44 |
| Tekken 3, arcade fight | 8.32 | 16.35 | 8.79 | 18.10 |

In a separate one-field diagnostic at each of the 25 checkpoints, each backend issued 409 GPU timing lists covering 2,892,842 textured samples. A further 12,502 samples used the ordered single-draw GPU shader. The lists accounted for 99.57% of submitted textured samples in these fields. Predicted work that is submitted twice counts twice.

### Why field time increased

The follow-up measured 2,048-entry lists, deferred completion clocks and the native fence state at each observation. [Deferred texture timing](ps1-deferred-texture-timing.md)

The shipped renderer computes the variable guest draw duration on the CPU, which lets the guest run ahead while the GPU renders many independent draws together. With GPU-owned timing, the FIFO needs the GPU's result to schedule the next command. Looking ahead in DMA amortizes that dependency across several draws. The current renderer still waits for the entire native command buffer, including the final shading pass, when the guest reaches the first textured draw that needs a result.

The table gives arithmetic means per field across all 25 scenes, with tracing enabled in both unmodified builds. It covers the same two 120-field windows in each scene on native Metal. The guest PC, instruction counts, exception count, DMA steps and GTE wait ticks matched in every window. The CPU spent an additional 5.50 ms per field inside GPU completion waits. Total field time increased by 5.42 ms. Subtracting the wait leaves 5.17 ms in the shipped core and 5.10 ms with GPU timing. GPU execution overlaps the host wait.

| Per-field measure | Shipped | GPU timing |
|---|---:|---:|
| Total field time | 5.86 ms | 11.28 ms |
| Host waiting for GPU completion | 0.68 ms | 6.18 ms |
| Native draw, fill and copy command-buffer GPU time | 0.52 ms | 2.64 ms |
| Host enqueue work | 0.04 ms | 0.22 ms |
| Host copying finished pixels | 0.02 ms | 0.07 ms |
| Native draw submissions, excluding fills and copies | 2.82 | 32.97 |

Across 6,000 measured fields in all 25 scenes, the core submitted 73,696 predicted lists. It collected 71,290 (96.7%) upon reaching a textured draw. It accepted 97.0% of all predicted entries, and 94.1% of lists completed intact. A partly consumed list required replay in 5.2% of cases. Recording potential draws on the CPU took 0.08 ms per field on average. The most frequent limit was 63 entries, which ended 49.8% of submitted lists. Another 22.8% reached the end of the available DMA words, 15.4% reached the 384-word preview bound, and 9.0% reached the pixel budget.

GPU preparation also costs time. Hardware timestamps inside the Metal command buffers attributed 21.6% of the four measured passes to grouping texture addresses, 32.7% to reconstructing the cache at slice boundaries, 30.6% to resolving the ordered samples, and 15.1% to final shading, blending and row timing. These shares cover GPU timing lists across the corpus. Two scenes issued no such lists in the sampled windows. Spider-Man spent 40.4% of its list time in the cache-boundary pass, compared with 16.2% in Need for Speed.

To test whether batching caused the waits, two series varied only the DMA preview bounds in five games and reversed the order of the second series. All 30 runs preserved their archived results. In the repeat, shortening Need for Speed's preview from 384 to 96 words increased predicted list submissions from 37.9 to 100.3 per field and mean field time from 20.50 to 31.62 ms. Expanding it to 1,536 words yielded 36.0 lists and 20.31 ms. At 384 words, 80.1% of that game's submitted lists had already reached the 63-entry limit. The wider preview improved Crash in both series. Spider-Man and Tekken took longer in both. The first series overlapped a build during part of its run. The second ran in isolation.

The next design test is to let the CPU run to the earliest guest event that can observe draw completion before collecting exact timing. This would allow larger batches while preserving the GPU's ownership of texture timing. Qualification must include FIFO readiness, GPUSTAT polling, DMA ordering and interrupts. [Per-game CPU and GPU measurements, Metal pass samples, controlled comparisons and test-only observers](ps1-texture-timing-profile.zip)

## PS1 VRAM transfers on Vulkan and Metal

The Nothing Phone (2) catch-up capture of Tekken 3 and Spider-Man pointed to the cost of waiting for draws and copying their results into guest VRAM. The previous renderer copied all 1,024 pixels on every row between the batch’s first and last destination rows. Vulkan now marks 32-pixel regions while validating spans, merges adjacent marked regions, and copies them after the same completion fence. The fixed map occupies 2 KiB per Vulkan renderer. Metal uses a contiguous copy from shared memory. In Mac tests with tracing off, the sparse-copy prototype took longer in several scenes on two passes with reversed build order. For example, Tekken took 8.61 vs. 8.46 ms per field on the first pass and 8.68 vs. 8.44 ms on the second.

The 25 archived 180-field scenes replayed twice per backend on the Mac, using desktop SwiftShader Vulkan and the iOS Metal implementation compiled for the Mac GPU. Each matched the archived video sequence checksum, final image, stereo stream and save state. Two scenes issued no readbacks in their reported trace windows. The following totals cover completed trace windows over both replays.

| Backend | Previous full-row extent | Actual copy | Reduction |
|---|---:|---:|---:|
| Desktop Vulkan | 7,435,493,376 bytes | 1,692,771,008 bytes | 77.23% |
| Native Metal on Mac | 7,525,326,848 bytes | 7,525,326,848 bytes | 0% |

Scanout also consumes outstanding CPU writes from the same tracker as draw submission. Reset, state restore and the first use of a new Vulkan context require a complete upload. Across the reported windows this changed display staging from 6,265,241,600 to 127,662,080 bytes on Vulkan and from 6,343,884,800 to 125,591,552 bytes on Metal. Nineteen scenes on each backend needed no scanout upload in those windows.

On Vulkan the old core at `ff3a683` reported the same full-row byte count as the new comparator for each of the 25 scenes. Tekken’s sampled readback fell 92.55%, Spider-Man’s 66.23% and Need for Speed’s 82.69%. The hardware backend can report a different number of completed commands at a window boundary. Compare bytes within a backend. [Trace counters](../building.md#ps1-playtest-trace)

### Nothing Phone (2) Vulkan playtest

On 9 December 2026, RetroPal 25.0.0+25 ran Obelisk `d4197c9` with OpenBIOS and tracing enabled on the Adreno 730. The six sessions in `ps1-vram-playtest.log` cover 25 minutes at normal speed. Rates below divide total core runs or successful frame publications by the sum of the reported host-window durations. Menus and boot are included. Readback savings compare actual bytes with the full-row extent for the same GPU submissions across complete 120-field windows.

| Game | Recorded seconds | Core fields/s | Frames published/s | Readback bytes saved | Missing audio frames |
|---|---:|---:|---:|---:|---:|
| Tekken 3 | 213 | 47.2 | 47.0 | 92.3% | 17,576 |
| Spider-Man | 491 | 53.5 | 51.2 | 73.5% | 210,084 |
| Need for Speed: Porsche Unleashed | 205 | 46.4 | 46.2 | 81.0% | 5,387 |
| Hercules | 382 | 47.2 | 46.1 | 78.7% | 37,676 |
| Harry Potter and the Sorcerer’s Stone | 42 | 49.8 | 47.4 | 69.1% | 36,886 |
| Marvel vs. Capcom | 169 | 56.4 | 53.8 | 77.1% | 13,909 |

Over 75,360 fields, Vulkan copied 22.44 GB of the 115.89 GB full-row extent (80.6% saved, decimal GB). The completion wait averaged 2.24 ms per field and copying the pixels averaged 0.21 ms. The six sessions recorded zero failed frame publications, core halts or sector-read errors. The Android thermal status remained 0 at all 154 samples. Process peak RSS reached 386.7 MiB. A seventh disc, Doom.chd, was refused at load with `obelisk_ps1_incomplete_disc=disabled`. The local Doom image previously booted under the explicit incomplete-disc option.

The previous capture, `ps1-fd618055-catchup.log` at `ff3a683`, averaged 40.8 published frames/s for Tekken and 54.5 for Spider-Man. The two captures have different play durations and player inputs. At the start, six Tekken windows and seven Spider-Man windows matched on guest PC, instruction and DMA counts, span coverage, sampled VRAM, sector reads and audio counters. Over those matching windows, mean draw completion fell from 1.12 to 0.45 ms per field in Tekken and from 0.88 to 0.59 ms in Spider-Man.

The largest sustained stall was in Spider-Man. Four consecutive windows ending at fields 17,161 through 17,521 averaged 18.6–26.8 ms per field waiting on the GPU, 12.7–21.1 ms of GPU draw work and 0.31–0.35 ms copying pixels. The GPU and host timing intervals overlap. Across the six host windows ending between runs 17,161 and 17,401, RetroPal published 17.0 frames/s and missed 100,058 stereo output frames. Harry Potter also recorded 14.6 ms of GPU wait per field in the window ending at 1,081. The next renderer investigation should attribute GPU time to serial draws, parallel draws, fills and copies, and count why each batch was submitted. The current trace combines their GPU durations.

## Physical Android graphics qualification

The Nothing Phone (2) (AIN065, Adreno 730, Android 16) displayed flat gray menu lettering, cars and scenery in Need for Speed: Porsche Unleashed with the shipped renderer at `2cfabd6`. The Android emulator and iOS Simulator displayed the textures. With identical starting VRAM and command bytes, the first 1,037-span native draw produced 2,503 different pixels on the handset. A shader readback located the first material-index lookup at byte 24,624 instead of 221,232, exactly the original offset modulo 65,536.

Vulkan and Metal now bind the span-to-material indices and palettes as a separate region of the existing staging buffer. During regeneration, the shader layout check rejects storage blocks with static member offsets of 64 KiB or more. The original handset also failed the synthetic polygon check at pixel `0x2b41`. The corrected core passed the default and diagnostic C probes on the handset, the Android emulator and the iOS Simulator, including polygon color, texture sampling and VRAM readback.

All three targets replayed the 25 checkpoints below twice for 180 fields each. Each matched the archived rolling video CRC, final image, complete stereo stream and serialized state. The Need for Speed race finished with a textured red Porsche, legible HUD and video CRC `4693a2d1`. A separate cold boot to field 2,599 produced the legible Quick Races menu on the handset and iOS Simulator, with PPM SHA-256 `37483b8a433a96143f7bbee01f9a7c36070147350ee92e3b4a8042dc85984aa2`. Coverage is limited to the listed scenes. The later Stage 1 test covers the Bust-A-Groove issue observed here. [Stage test](#stage-1-controller-and-geometry-fixes)

## Shared RAM word access

Comparing `3524165` with `f996378`, mean field time improved in 25 of 25 iOS scenes and 24 of 25 Android scenes. The median reductions were 10.48% and 10.94% respectively. Nightmare Creatures II on Android took 1.6% longer on the first pass. Reversing the build order gave a shorter runtime for the RAM change. The archive preserves both passes.

## CPU scheduling after an ordinary instruction batch

The preceding R3000A census found that 60% of batch attempts in Crash, 67% in Tekken and 63% in Spider-Man retired zero instructions. One source of these attempts was a partial batch ending at a device access or coprocessor instruction. The PS1 board now advances the peripheral clocks for the instructions already retired and proceeds directly to its usual single step. That step arbitrates DMA, samples interrupts and handles coprocessor stalls. A batch that reaches a device or field deadline still returns to the scheduler before executing another instruction. [Instruction counts](r3000a-blocks-f996378.zip)

The control used the shipped native VRAM copy revision `a430f69`. Each build replayed the same 180 fields twice per scene. The rolling video CRC, final RGB, complete stereo recording and final save state matched the archived checkpoint outputs for all 25 discs across both platforms. Contra and Doom used the existing incomplete-disc option after strict refusal. The table gives the median per-scene reduction in host time. P95 uses the mean of the two replay P95s for each build and scene. [Timing for each build, replay and order](ps1-scheduler-replays.csv)

| Platform | Scenes with shorter mean | Median reduction in mean | Median reduction in P95 |
|---|---:|---:|---:|
| Android Vulkan emulator | 24/25 | 3.19% | 2.93% |
| iOS Metal simulator | 23/25 | 4.62% | 4.79% |

The seven-scene repeat reversed the order of the two builds and measured shorter means for every scene on both platforms. The median reductions were 4.10% on Android and 4.26% on iOS.

On Android, Dragon Ball Z took 1.78% longer in the full pass and 0.44% less time in the opposite order. On iOS, Metal Gear Solid – VR Missions and NBA Fastbreak took 0.01% and 0.53% longer respectively. Their reversed runs took 8.09% and 0.89% less time.

The regression test schedules a CD sector around a timer read and checks the guest PC and remaining cycle budget at the VFS boundary and after resuming. Run `cargo test --locked --offline -p obelisk-core-psx --lib sector_deadline`. The existing differential test compares single stepping with batched execution across timer reads, load delays and self-modifying code.

The portable check, Rust 1.88, 16-target cross-check and serial release benchmarks passed. Android and iOS each passed 425 default-feature and 434 all-feature Rust tests, the C ABI layout check and both C release probes.

### Where narrower RAM accesses matter

An untimed build counted successful ordinary RAM instructions in the same 25 iOS scenes. The two replays agreed on every field, and all scenes matched the release video, PCM and final state. Crash, Spider-Man and Tekken also reproduced each field's counts on Android. Across scenes, byte and halfword loads and stores accounted for a median 1.38% of batched instructions and 6.88% of batched RAM transfers. The share of batched instructions ranged from 0.05% in NBA Fastbreak to 5.72% in Need for Speed. Only Need for Speed and Nightmare Creatures II exceeded 5%. Scalar MMIO, cache-isolated stores and failed attempts are excluded.

These counts give a byte/halfword fast path relatively little work to accelerate in most scenes. Profile ordinary instruction fetch next, which is common to every batch. To repeat the census, apply the observer patch to the scheduler revision and replay the archived checkpoints. The counters are absent from release builds. [Counts by game and opcode, with observer patch](ps1-ram-widths.zip)

## Native VRAM copies

In a two-second iOS sample of NBA Fastbreak, 1,136 of 1,638 main-thread samples were inside a Metal wait below the guest VRAM copy command. The ordered GPU kernel copied a full display buffer one pixel at a time. The parallel kernel assigns a workgroup to each destination row and a lane to each packed pixel pair. The shared Rust check verifies that the source and destination rectangles are disjoint after both axes wrap. Unaligned or overlapping copies retain the ordered 128-pixel buffering. Each half of a packed word keeps its own mask protection. Guest cycles and cache invalidations follow the same command path on both backends.

In a separate untimed count over the same 180 fields, NBA Fastbreak issued 180 eligible copies totaling 14,745,600 pixels. Need for Speed issued 244 totaling 32,944 pixels, and Tekken issued four totaling 4,096 pixels. The other 22 scenes issued none. The dedicated copy shader (`a430f69`) took NBA's licensing-screen replay from 35.26 to 3.46 ms on Android and 32.29 to 3.83 ms on iOS. The reversed comparison measured 90.4% and 88.4% shorter means respectively. Need for Speed's race went from 12.09 to 11.82 ms on Android and 12.37 to 12.01 ms on iOS. Its reversed runs measured 4.3% and 3.1% shorter means. Four copies in Tekken were insufficient to establish a game-speed gain.

An initial prototype shared a shader between fills and copies. Four further paired iOS comparisons showed GTA taking longer despite issuing no copy commands. The final build keeps the existing fill shader byte-identical and uses a dedicated copy kernel. Across all 25 scenes the median change in mean field time was +0.83% on Android and -0.36% on iOS (positive means shorter). Menu timings and the GPU readback cost are included. A second run reversed build order for 7 scenes including the active copy workloads and first-pass outliers. Metal Slug X, which issued no VRAM copies in its checkpoint, measured 4.1% longer on iOS in the full pass and 1.9% longer on the reversed pass. Contra also took 0.21 ms longer on its iOS repeat (6.49 to 6.70 ms). The timing archive labels the prototype `transfer` and the shipped implementation `copy`.

| Disc | End of measured scene | First field | Android mean ms, RAM → GPU change | iOS mean ms, RAM → GPU change |
|---|---|---:|---:|---:|
| Bust-A-Groove | Character selection fades to black | 3950 | 6.02 → 6.17 | 7.40 → 6.65 |
| Castlevania - Symphony of the Night (USA) | Richter on the castle stairs | 4450 | 5.92 → 5.94 | 7.16 → 6.60 |
| Contra - Legacy Of War | Top-down combat | 4800 | 5.79 → 5.72 | 6.46 → 7.12 |
| Crash Bandicoot 1 | N. Sanity Beach | 3600 | 6.90 → 6.93 | 7.48 → 7.43 |
| Digimon World (USA) | Jijimon dialogue | 4600 | 4.23 → 4.13 | 4.61 → 4.77 |
| Disney's Hercules Action Game (USA) (Rerelease) | Pause menu over level | 7200 | 8.75 → 8.81 | 9.22 → 9.43 |
| Disney's Tarzan (USA) | Pause menu over level | 7200 | 7.15 → 7.08 | 7.37 → 7.35 |
| Doom | Paused first-person level | 3200 | 5.16 → 5.04 | 5.32 → 5.40 |
| Dragon Ball Z - The Legend | Episode story text | 4770 | 3.66 → 3.61 | 4.23 → 3.86 |
| FIFA 98 - Road to World Cup | Controller/team menu | 3600 | 5.06 → 4.91 | 5.60 → 5.45 |
| Gran Turismo 2 (USA) (Arcade Mode) (Rev 1) | Corvette on track | 5370 | 10.40 → 10.34 | 10.63 → 10.77 |
| Grand Theft Auto (USA) | Car on city street | 3600 | 4.00 → 3.93 | 4.34 → 4.30 |
| Harry Potter and the Sorcerer's Stone (USA) (En,Fr,Es) | Language selection | 7100 | 5.59 → 5.59 | 6.18 → 6.22 |
| Marvel vs. Capcom - Clash of Super Heroes (USA) | Intro graphic | 4660 | 5.22 → 5.18 | 5.43 → 5.58 |
| Metal Gear Solid - VR Missions | Paused VR mission | 4730 | 4.64 → 4.64 | 4.87 → 4.89 |
| Metal Slug X (USA) | Mission on foot | 3280 | 4.45 → 4.34 | 4.61 → 4.80 |
| Mortal Kombat - Special Forces | Prison yard | 3650 | 5.91 → 5.95 | 6.25 → 6.32 |
| NBA Fastbreak '98 (Europe) | Midway licensing splash | 3490 | 35.26 → 3.46 | 32.29 → 3.83 |
| Need For Speed 5 - Porsche Unleashed | Porsche on track | 4950 | 12.09 → 11.82 | 12.37 → 12.01 |
| Nightmare Creatures 2 | Street level | 3770 | 11.01 → 11.03 | 11.74 → 11.64 |
| One Piece - Grand Battle 1 | Character selection | 3000 | 5.17 → 5.10 | 5.29 → 5.36 |
| Resident Evil 2 - Dual Shock Ver. (USA) (Disc 1) | Raccoon City street | 7100 | 4.88 → 4.80 | 5.08 → 5.12 |
| Spider-Man (USA) | Rooftop | 5450 | 7.66 → 7.65 | 7.98 → 7.89 |
| Tekken 3 (USA) | Arcade fight | 3720 | 9.25 → 9.21 | 9.52 → 9.68 |
| Tony Hawk's Pro Skater 2 (USA) | Skater on ramp | 4600 | 7.50 → 7.48 | 7.83 → 7.84 |

## Bust-A-Groove

The original screenshot at field 4,129 was completely black. In fresh boots on both platforms, every field from 4,092 through 4,211 had zero nonblack pixels. The game then displayed the Stage 1 matchup. Field 4,249 had 77,339 nonblack pixels out of 131,072 and the PPM SHA-256 was `157bcf209dba23ee8c544b590fa91f9fe860d2f81551cd008b91f58775efda8e`. Checksums of all 5,100 presented fields and the stereo stream matched between platforms. The operator probe now prints the nonblack pixel count when saving a screenshot.

A separate replay with no button presses after field 4,205 showed stretched dancer geometry, then reached Retry/Quit after Ready. Beetle PSX reached a dance with recognizable characters on the same CHD and input timeline. Two iOS replays from the menu state confirmed that input still works. At field 5,549 the idle run remained at Retry/Quit. Down at field 5,100 and Cross at 5,190 returned to the title screen. A scalar-only R3000A replay from field 3,950 reproduced the same cumulative video CRC (`fdaefdd0` through field 4,999), final framebuffer and stereo bytes. The drive trace shows a double-speed XA read with file 1, channel 0, followed by guest-issued Mute and Pause commands after the menu appears. The later GTE and DMA experiments isolated two independent causes. To reproduce the transition, use the digital-pad timeline for Bust-A-Groove from the archive, capture field 4,129 with `--fields 4130`, then capture the matchup with `--fields 4250`. For the uninterrupted stage intro, omit the input events at 4,450 and later.

### Stage 1 controller and geometry fixes

The Stage 1 dancers stretched across the furnace because the GTE used a stale Y component during interpolation. Three consecutive CPU writes to IR1, IR2 and IR3 reach the GTE on successive ticks. GPF multiplies each component by IR0, and GPL adds each product to its accumulator. Sampling the middle input one tick after issue changes the synthetic GPF result from `[10, 0, 14]` to `[10, 12, 14]`. The test exercises both commands and checks the cutoff for a later write. The published console sweeps bracket the outer lanes. The middle-lane cutoff is inferred from the pipeline and the guest instruction sequence. [GTE regression](../../crates/obelisk-core-psx/src/devices/gte/port/tests.rs) · [Console load-pair measurements](https://psx.wiki/tests/cpu-load-pairs/)

Retry/Quit was the game's pause screen. During an empty GPU ordering-table chain, the previous DMA scheduler let the CPU retire one instruction every ten clocks. The pad returned its digital ID, but the firmware cleared the previous serial interrupt 1,660 clocks after starting the second byte. Its next acknowledgement had already arrived at clock 1,500. The guest marked player one disconnected for one poll and paused with Start released.

The shared DMA controller now provides a three-clock bus grant during each ten-clock interval between consecutive list headers when the first node is empty. The overall period follows the SCPH-5501 measurement of 21,040 clocks for 2,048 empty nodes with 1,064 CPU polls. The division into seven transfer clocks and three bus-grant clocks is an estimate. The existing pad pulse, byte rate and IRQ rules apply throughout. A synthetic guest sends two controller bytes during a cyclic list, clears the first interrupt and receives the second one. A separate test changes the next header in RAM before DMA fetches it. [DMA and serial regression](../../crates/obelisk-core-psx/src/ps1/tests.rs) · [DMA timing measurements](https://psx.wiki/tests/dmatime/) · [CPU access during DMA](https://psx-spx.consoledev.net/dmachannels/#cpu-operation-during-dma)

**Retail verification.** On the Android 16 arm64 emulator with Vulkan and the iPhone Duo simulator with native Metal, OpenBIOS booted the supplied PAL CHD. Both ran from power-on through field 10,800. The player released all buttons after field 4,205. Both dancers animated, rhythm prompts advanced, and the game displayed “You Lose” after the song. From field 3,950 onward the rolling video CRC was `708574b5`. The full stereo capture for that window and the ending save state matched across backends. An extended desktop run continued through Continue, Game Over and the title.

To reproduce the dance, use the archived button timeline through `4206:0` and stop at `--fields 10801`. To score the first three moves, append `5230:100,5233:0,5315:1,5318:0,5343:80,5348:0,5404:1,5408:0` and capture field 5,426 with `--fields 5427`. In each hexadecimal mask, a set bit selects the corresponding RetroPad button. [Retail replay timeline](ps1-25-game-replays.zip)

Player one earned the displayed three-move combo on both emulators. RetroPal's operator probe captured identical 512×256 images and identical 44.1 kHz stereo WAVs for fields 5,200–5,426. This exercises timed pad input, game judgement and sound generation. The handset's speaker latency and the acceptability of beat timing to a human player still require a physical playtest.

**25-game check.** On each backend, all 25 games ran from a cold boot through their archived window. Independent runs restored each saved window and replayed 180 fields with batch and single-sample audio callbacks. Rolling video, final image, stereo PCM and ending state matched the scalar renderer running the corrected scheduler in every window. The packaged Android arm64 library and iOS simulator framework reproduced all 25 restored results. The portable, Rust 1.88, cross-target and benchmark gates passed, along with 450 all-feature workspace tests. [Per-game hashes and field times](ps1-gte-dma-replays.csv)

Changing CPU availability affects the guest clock. Against the previous RetroPal pin `016ba48`, 21 of 25 restored final images and 18 of 25 cold-boot final images matched exactly. The seven different cold captures still showed Crash on the beach, Digimon's dialogue, Tarzan's pause menu, both racing games on track, Nightmare Creatures 2 in its corridor and Tekken in an Arcade fight. Tekken drew a different opponent and arena. Differences in video, audio and state are recorded separately in the CSV.

**Field time.** Every restored scene had a lower mean against the pre-residency baseline `d4197c9` in two paired runs on both platforms. Each comparison used 360 measured calls per scene and included the test frontend's GPU readback. In the reverse-order run the mean across scenes fell from 6.79 to 4.51 ms on iOS and from 6.97 to 5.33 ms on Android. Android P95 rose 0.32 ms for Crash and 0.04 ms for Digimon in that run. In the first run, Digimon on iOS and Crash on Android each rose 0.05 ms at P95. An 85.03-second Mortal Kombat field inflated the first iOS baseline mean. Both rounds retain the original measurements. These are emulator comparisons on one M4 Pro host. [Per-scene means and P95s for both rounds](ps1-gte-dma-replays.csv)

## Verification

The host portable, Rust 1.88, 16-target cross-check and release benchmark stages passed. Both mobile test environments passed 424 default and 433 all-feature Rust tests, the C ABI layout check and both release C probes. The copy probe checks packed mask preservation for a source that wraps horizontally and the existing overlapping-copy cases. The generated Metal and Vulkan assets match their GLSL source, and the transfer SPIR-V passed validation for Vulkan 1.1. The strict Linux Vulkan runtime gate and physical phone timing were outside this run.
