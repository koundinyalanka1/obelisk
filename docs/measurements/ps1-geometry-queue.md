# PS1 draw queues, Vulkan waits and the 16 ms budget

At Obelisk `main` revision `be503a1`, Android and iOS use the geometry-clock render path in RetroPal's build recipe. Vulkan groups pending fences when the CPU needs to observe shared VRAM. The experiments below name their original controls so that old results can be reproduced. [Queue implementation](../../crates/gpu-hal/src/vulkan/ps1.rs) · [Core feature definitions](../../crates/obelisk-core-psx/Cargo.toml)

## Direct SPECIAL operations on 18 December 2026

The [CPU interpreter](../../crates/cpu-r3000a/src/execute.rs) now handles fixed shifts (SLL, SRL and SRA) and unsigned addition (ADDU) in the first SPECIAL dispatch. The [preceding build](#integer-decode-and-scanout-submission-on-17-december-2026) had already excluded these words from the cache. It tested membership, unpacked the operands and then dispatched again. Now scalar steps and ordinary-memory bursts share the direct calculation. Both return a write effect to the existing retirement code. Other SPECIAL functions keep the same full-word cache check during bursts. The 256 entries, guest clock, exception handling, register-zero rule and branch and load delays are unchanged.

The new [instruction test](../../crates/cpu-r3000a/tests/instruction_pairs.rs) uses independently computed register results, since comparing the two decoders alone would miss a shared arithmetic bug. It runs 4,096 combinations of function, shift loop index and destination, including a pending load to the source register, an overlapping destination, a negative value for arithmetic shifts and a wrapping sum. It checks every register and the PC after the next NOP.

The Android ARM64 release disassembly shows direct conditional branches to all four operations. The size of the compiled Machine::run_budget function fell from 5,808 to 5,516 bytes. This verifies the generated control flow. Instruction placement and register allocation also changed, so size cannot establish performance on ARM64.

### Paired measurements

RetroPal's `docs/measurements/ps1-special-30.zip` contains the two cumulative patches against `a3d29a0`, build identities, recorded inputs, firmware and state hashes, measurement rows and offline analysis. The control is the exact split-decoder binary from the previous comparison. These timings are fresh. Each scene uses two visits with reversed starting order and two audio callback modes per visit. Linux used 180 fields per pass. Android used the matching first 56. The [deadline definition](#measuring-the-deadline) and paired scanout shader stayed fixed. Fields can repeat a picture. No frontend displayed them.

### Linux software Vulkan

| Metric over 30 games | Split decoder | Direct SPECIAL |
|---|---:|---:|
| Median unpaced fields/s across games | 178.23 | 166.32 |
| Unpaced mean and P95 at most 16 ms | 28 | 28 |
| Scheduled calling-thread mean | 5.761 ms | 5.547 ms |
| Mean time from call entry to scanout submission | 5.849 ms | 5.632 ms |
| Mean measured fence wait | 0.090 ms | 0.085 ms |
| Mean submission to completion | 3.220 ms | 3.130 ms |
| Pooled completion mean | 9.084 ms | 8.777 ms |
| Pooled completion P95 | 18.504 ms | 17.839 ms |
| Completion mean and P95 at most 16 ms | 14 | 16 |
| Late returns | 1,053 | 782 |
| On-time returns with definitely late scanout | 790 | 649 |
| Total confirmed late fields of 21,600 | 1,843 | 1,431 |

The 30 individual throughput ratios had a median gain of 0.68%. Seventeen scenes improved. Medians of raw rates in the table can move differently because games change rank. Seven initial losses persisted in a separate two-visit reverse-order test. Metal Slug X lost all four visits. All seven used less calling-thread time when the two builds alternated on logical CPU 3, including a 1.67% reduction for Metal Slug X. In that diagnostic, the test frontend waits for its Vulkan queue before handing off to the other process. It checks that paired fields never overlap. This changes queue overlap and cannot establish gameplay speed.

Across 21,600 alternating field pairs, 26 games used less calling-thread time, 24 on both visits. Median within-game time changes were −2.76% for the calling thread, −2.79% for elapsed calls and −1.05% through the diagnostic drain. In the independent paced comparison, restricting analysis to pairs with host CPU steal within two percentage points gave 827 → 698 confirmed late fields of 15,120. Every game still missed at least one deadline.

### Decode cache activity

Separate diagnostic builds agreed on all 183 counters per scene. Of 545,273,954 SPECIAL operations entering the burst decoder, 143,192,256 were ADDU and 167,372,788 were fixed shifts. Of the other 234,708,910 operations, 11,127,988 missed in the current cache. The miss percentage excludes direct operations. The diagnostic records the workload of these Linux windows only.

A test-only build tracked seven sets of cache tags on the same live instruction stream. It never used these tags to execute an instruction. The control tags reproduced the exact per-scene miss count and all CPU counters stayed identical. All 30 image, PCM and final state checks passed. The key used in production is `word ^ (word >> 9) ^ (word >> 17)`. The simulation compared its low bits with a different pair of shifts and the high bits of a multiplicative hash. The two-way layouts use least-recently-used eviction in 128 sets.

| Layout | Misses | Miss rate | Scenes with fewer / more misses |
|---|---:|---:|---:|
| Current 256 slots | 11,127,988 | 4.74% | 0 / 0 |
| 256 slots, shifts 11 and 18 | 11,723,692 | 4.99% | 20 / 10 |
| 256 slots, multiply | 14,198,470 | 6.05% | 15 / 15 |
| 512 slots, current key | 5,638,812 | 2.40% | 30 / 0 |
| 512 slots, multiply | 6,503,176 | 2.77% | 25 / 5 |
| Two-way, current key | 5,624,442 | 2.40% | 29 / 1 |
| Two-way, multiply | 6,156,432 | 2.62% | 27 / 3 |

The two-way layout with the current key reduced total misses the most. It raised Metal Slug X from 10.01% to 12.55%. The 512-slot layout with the same key reduced that scene to 1.30% and Resident Evil 2 from 10.34% to 2.80%. It reduced the total by 49.33% and would add 2 KiB of decoded fields per CPU. This makes it a candidate for a measured trial. The simulator cannot tell us if the extra footprint costs more time than it saves. Both timed builds still use 256 slots.

### Android throughput and pacing

The two Android 15 guests used x86-64 translation and SwiftShader without KVM. They split the 30 scenes evenly. The displays were asleep. All comparisons checked ending image, audio and save state, with rolling video checks on each unpaced run and warm-up. The median within-game unpaced change was +1.57%, with 16 gains. Among 35 paired visits within two percentage points of CPU steal the median change was −2.99%. Host scheduling materially affects this result.

The independent marker probe showed a higher rate in 17 games. Median rate rose from 9.03 to 9.33 Hz, while the median P95 marker gap grew from 170.75 to 179.91 ms. Every scheduled field on both builds missed its native deadline. On 6,535 of 6,720 trial fields, CPU time on the calling thread exceeded the period on its own. This includes driver work. The translated guests cannot establish mid-tier handset performance.

Each of the 14 initial throughput losses received two additional visits, reversing order and running a single guest workload at a time. A host repository search overlapped the first Contra retest. We preserved that capture separately and repeated the whole retest on the same guest. The reported change was +1.13% in the isolated retest and +105.11% during the overlap. The original primary pair stayed intact. Five games lost both aggregate comparisons. Only Xenogears lost all four individual visits, with throughput changes of −11.66% and −9.30%. Calling-thread time rose by 7.26 and 6.63 ms per field respectively. The alternating Linux check also found a 0.64% CPU increase. Those measurements identify a repeatable outlier without establishing its cause.

### Isolated CPU checks

The five generated workloads used ten alternating pairs per host with 8,388,608 measured guest instructions per visit. Each stream produced the same final CPU digest in both builds on every host. The entries show median paired changes in elapsed time. Negative means faster.

| Stream | Linux | Android 2c | Android 4c |
|---|---:|---:|---:|
| Immediate arithmetic | +3.97% | +25.62% | +27.77% |
| Branch | +25.25% | +20.49% | +33.09% |
| SPECIAL | +10.14% | −33.54% | −29.46% |
| Mixed | +8.32% | −7.16% | −5.03% |
| Loads | +4.20% | −1.03% | −5.77% |

A second executable recorded both the calling thread's CPU clock and elapsed time. Linux pinned this probe to logical CPU 3. The following table uses the CPU clock. These programs exclude the graphics driver and use test RAM.

| Stream | Linux | Android 2c | Android 4c |
|---|---:|---:|---:|
| ADDU | −13.83% | −12.61% | −10.16% |
| Fixed shifts | −2.22% | −12.84% | −11.45% |
| XOR in distinct slots | −2.62% | −19.47% | −15.28% |
| XOR with conflicts | +2.30% | −21.78% | −14.82% |
| Same SPECIAL program | −10.42% | −26.40% | −28.94% |

The two Linux tests disagree on the direction of the SPECIAL result. They differ in CPU affinity, executable layout and clock sampling. The Android results consistently favor the changed register operations. Even unchanged primary operations can change in cost when inlining and register allocation change. Individual synthetic streams do not establish whole-game gains. No physical Android hardware or Apple SDK was available. Both QEMU processes crashed after acknowledging shutdown. All captures were already saved and the offline analysis rechecked all rows and output digests.

## Integer decode and scanout submission on 17 December 2026

The [interpreter](../../crates/cpu-r3000a/src/execute.rs) now separates primary opcodes 1–15 from SPECIAL register operations. A primary integer word uses its immediate or jump field directly. BEQ and BNE still read the second source register. Only SPECIAL instructions use the eight-byte decode record. Its 256 slots retain the full live word check and do not participate in guest state. The branch, load delay, overflow and retirement rules are unchanged.

RetroPal's `docs/measurements/ps1-cpu-30.zip` records both cumulative patches against `a3d29a0`, the core identities, identical controller inputs and the firmware and state hashes. The control is the [paired scanout release](#paired-vulkan-scanout-on-17-december-2026). Both builds use that shader and geometry timing. No timing observation was reused from the prior experiment.

### Where the work went

Of 18,574 Linux calling-thread samples on the control, 47.2% landed in `Machine::run_budget`, which includes inlined CPU execution and board scheduling. A separate instrumented pair counted 675,008,876 primary and 545,273,954 SPECIAL words entering the integer burst decoder. This excludes NOPs handled before dispatch and work skipped by proven loops. All 55 counters matched for every scene. Of 16,426,122 read-only period checks, 1,016,208 found a cycle. Those proofs skipped 347,723,362 ticks of repeated host work while advancing guest time normally.

For primary opcodes the Android ARM64 release previously extracted the register destination from bits that belong to the immediate, packed it with the other operand fields and unpacked them before dispatch. The updated block contains 15 AArch64 instructions compared with 28, counting after the opcode-zero test through the indirect branch. This count excludes the selected handler, including the BEQ and BNE register loads. The archive checks these instructions against both stripped builds. Static instruction counts cannot establish runtime on ARM devices.

| Synthetic interpreter stream | Median paired time change | Faster pairs out of 10 |
|---|---:|---:|
| Immediate | −18.61% | 10 |
| Branch | −26.13% | 10 |
| Register operations | −11.02% | 9 |
| Mixed | −19.22% | 10 |
| Loads | −9.03% | 9 |

The generated streams use the CPU crate's test RAM and 8,388,608 measured instructions per visit. Each stream produced one identical serialized CPU digest across both builds. This test excludes the PS1 board, GPU and device scheduling. It measures a different compiled instance of the interpreter from the gameplay build.

### Linux gameplay and scheduling

| All 30 games | Paired scanout control | Split decoder |
|---|---:|---:|
| Median unpaced fields/s | 174.22 | 165.70 |
| Unpaced mean and P95 within 16 ms | 29 | 28 |
| Scheduled mean calling-thread CPU | 5.511 ms | 5.266 ms |
| Scheduled mean entry to scanout submission | 5.560 ms | 5.334 ms |
| Mean time in measured fence waits | 0.052 ms | 0.067 ms |
| Scheduled mean submission to scanout completion | 2.686 ms | 2.797 ms |
| Combined completion mean / P95 | 8.263 / 16.403 ms | 8.142 / 15.121 ms |
| Scenes with completion mean and P95 within 16 ms | 21 | 20 |
| Confirmed late returns | 743 | 465 |
| On-time return with definitely late scanout | 479 | 480 |
| Total confirmed late / 21,600 | 1,222 | 945 |

Each Linux build covered two visits, two audio callbacks and 180 fields per pass per scene. The one-timestamp test used the [same calibrated deadline definition](#measuring-the-deadline) as the preceding experiment. Calling-thread CPU overlaps wall intervals. The completion P95 across all fields improved, while the number of games meeting the gate fell by one. For pairs within two percentage points of CPU steal, confirmed misses increased from 605 to 652 across 18,000 fields per build. The apparent overall gain depended on host conditions.

Unpaced throughput improved in 13 games. Median paired change was −1.11%. Of the 17 initial losses, 11 remained slower in a second two-visit comparison with the starting order reversed. Bust-A-Groove, Dragon Ball Z The Legend, Marvel vs. Capcom and Suikoden II lost all four visits.

### Alternating one field at a time

Two Linux processes took turns on the same logical CPU. Each restored the same state, processed the same input and drained its Vulkan queue in the test frontend after each call. The order switched for the second visit. The archive checks all 21,600 field pairs for non-overlap, CPU placement and the expected final image, PCM and state. The extra drain changes how much work can overlap. It is absent from the core and from the primary timing test.

Calling-thread time fell in only 6 games and rose by a median 0.97%. Elapsed call time rose by 0.75% and time through the extra drain rose by 0.24%, using medians of within-game changes. Among the 11 repeated Linux throughput losses, 3 used less calling-thread time in this test. The isolated instruction gains do not establish a consistent reduction in gameplay cost.

### Android results

Each Android 15 guest used x86-64 CPU translation and SwiftShader. The 2-vCPU / 4 GiB and 4-vCPU / 6 GiB machines split the same 30 windows evenly and shared the Linux host. They cannot be ranked because their scenes differ. Each primary arm has two visits per scene, with two 56-field audio passes in each visit. The unpaced and paced tests use different probes and independent visits. The unpaced test reads back every field. The paced test observes a marker on the queue and checks the final image. No app presented the images.

Compared with paired scanout, median within-game throughput fell 6.42%. The median paced rate across titles changed from 9.91 to 9.90 Hz, while the median of the individual rate changes was −2.69%. Twelve scenes improved on that measure. Both versions missed all 6,720 scheduled deadlines. Calling-thread CPU alone exceeded a native period on 6,455 control fields and 6,511 trial fields.

Of the 24 games that were slower on Android, 12 remained slower in a separate reverse-order comparison. The retests ran one guest at a time. The 12 losses on the two-core guest yielded nine repeated losses. The 12 on the four-core guest yielded three. The two groups have different games and cannot establish a core-count effect. In the primary 48 paired visits with host steal within two percentage points, the median rate change was −8.63%. In the corresponding 39 retest pairs it was −2.00%. The table identifies the four scenes that lost all four Android visits. The final column is a separate diagnostic on Linux.

| Scene | Android rate change | Android retest | Calling-thread increase on retest | Linux alternating CPU time change |
|---|---:|---:|---:|---:|
| Tarzan | −3.52% | −19.37% | 15.58 ms | +1.55% |
| Metal Gear Solid VR Missions | −10.48% | −4.46% | 1.30 ms | +1.78% |
| Spider-Man | −20.08% | −2.99% | 2.96 ms | +0.45% |
| Tony Hawk’s Pro Skater 2 | −9.33% | −3.56% | 3.56 ms | +1.22% |

All four increased calling-thread time in both Android aggregates and the alternating Linux comparison. Calling-thread CPU includes host driver calls. Further attribution requires measuring instruction fetch and retirement separately from submission and driver work. No game-specific behavior was introduced.

### Which instructions to investigate next

After the game replays, the two Android guests ran the same five generated instruction streams as Linux. Percentages are the medians of within-pair changes in elapsed time over ten alternating pairs per guest. Negative means faster.

| Synthetic stream | 2c elapsed change | 4c elapsed change |
|---|---:|---:|
| Immediate arithmetic | −29.21% | −30.18% |
| Branch | −13.53% | −27.92% |
| SPECIAL register operations | +10.90% | +7.64% |
| Mixed | −5.72% | −3.26% |
| Loads | −36.97% | −35.36% |

The SPECIAL case slowed down in seven pairs on the two-core guest and nine on the four-core guest. This stream includes ADDU, XOR, OR, SUBU, SLL and AND. Across the full Linux replay counters, unsigned addition and constant shifts accounted for 310,565,044 of 545,273,954 SPECIAL instructions entering the burst decoder. These frequent instructions already bypass the cache. The ARM64 disassembly still shows a test for those four functions followed by general dispatch. Investigate a direct path to the same ALU operations and retire them with exactly the same pending-load and branch behavior. Keep the shorter primary path and compare the five streams again before interpreting any gameplay result.

The 12 repeated Android losses had a median SPECIAL share of 51.07% among the counted integer operations. In the six initial gains it was 35.37%. The shares use 180-field Linux windows. The Android titles ran the first 56 fields of those windows, and other work differs across scenes. This is a hypothesis for profiling. The data cannot attribute the entire slowdown to the decoder.

Both virtual devices were asleep before the first timed game and remained asleep at the end. The initial sleep check timed out during the transition. The same processes completed all visits after the extended check. Both host emulator processes acknowledged the console shutdown command and then exited with segmentation faults. All measurements and output digests had already been saved. The analysis rechecked the complete record counts, ordering and signatures after shutdown. This is a teardown defect in the test environment. No physical device or native Metal execution was available.

## Paired Vulkan scanout on 17 December 2026

The [paired shader](../ps1-geometry-checkpoint.md#paired-vulkan-scanout) reduces the time to convert packed VRAM into a Vulkan image. Whether the entire field finishes on time also depends on the calling thread, earlier commands and system scheduling. RetroPal's `docs/measurements/ps1-scan-30.zip` contains the source patches, raw timings, checksums and offline analysis. Both patches start at `a3d29a0`. The control is the same packed cache and palette build tested below. Firmware, restore point, controller transitions, audio modes, interpreter and guest timing match within each scene.

### Measuring the deadline

The test frontend calibrated Vulkan timestamps against the monotonic host clock at the beginning and end of each pass. A timestamp after the transition to sampled layout measures scanout completion. An optional earlier timestamp after the transition to writable layout separates the interval waiting for scanout to begin from the scanout interval itself. The latter includes the final image transition. Neither interval isolates shader instructions from software driver scheduling.

For the same unchanged control binary and 21,600 scheduled fields per mode, the single timestamp gave an 18.05 ms completion P95 with 1,580 confirmed late fields. Two timestamps gave 18.16 ms with 1,451 late fields. Of 642 misses starting a streak with two timestamps, 140 had a late core return. For the other 502, scanout had already started late in 255 and crossed the deadline during conversion or the last transition in 247. The visits ran at different times. Use the two modes as separate checks.

Completion time starts at actual call entry and ends at the later of return and calibrated scanout completion. A confirmed miss counts a return past the scheduled native deadline or a scanout past it even at the earliest plausible calibrated completion. The marker observed on the frontend thread can arrive later. The 16.00 ms target uses elapsed time, so a late call can finish in less than 16 ms and still miss its scheduled deadline.

### Conversion and edge cases

The first RGB555-only change left the single-pixel RGB24 loop in place. On SwiftShader, its 640 × 480 RGB24 median paired batch duration rose 36.9%. The final implementation pairs both formats. No driver or game name selects the shader. The table shows the median percentage change across eight paired batches of 12 dispatches each. Each column is an independent run. Times include queue submission and waiting for the batch. Negative values mean faster completion.

| Synthetic case | Mesa 1 | Mesa 2 | SwiftShader 1 | SwiftShader 2 |
|---|---:|---:|---:|---:|
| RGB555, 320 × 240 | −22.2% | −25.0% | −20.3% | −36.8% |
| RGB24, 640 × 480 | −27.2% | −24.6% | −49.0% | −48.5% |

Both drivers ran on Linux. The 20 generated cases include all 65,536 halfword values in both positions, odd widths, wrapping, odd origins, RGB24 and blanking. An independent oracle compares every output byte after clearing the destination to a sentinel. The Rust dispatch test covers widths 1 through 1024 at four source origins. The independent display fixture checks odd starts at 101 and 865, including the wrapped last pixel. Every sampled gameplay display was enabled RGB555 with even X. The synthetic tests cover combinations the replays did not exercise.

### Linux gameplay

Two visits per build, each with two 180-field audio passes, give 720 fields per game. Separate throughput, one-stamp and two-stamp comparisons use identical replay inputs. Each pair reverses order for the second visit.

| Mesa, 30 scenes | Packed cache control | Paired scanout |
|---|---:|---:|
| Unpaced mean and P95 within 16 ms | 25 | 27 |
| One timestamp, completion mean and P95 within 16 ms | 22 | 26 |
| One timestamp, completion mean / P95 | 7.953 / 14.511 ms | 7.707 / 14.440 ms |
| One timestamp, confirmed late / 21,600 | 773 | 786 |
| One timestamp, late return or marker / 21,600 | 845 | 864 |
| Two timestamps, scanout mean / P95 | 1.325 / 2.879 ms | 1.159 / 2.551 ms |
| Two timestamps, completion mean / P95 | 9.763 / 21.643 ms | 9.675 / 20.899 ms |
| Two timestamps, confirmed late / 21,600 | 2,089 | 2,048 |

Mean scanout fell 12.5% across the two-stamp fields and improved in 26 scenes. The host reported about 4.5% CPU steal in that comparison and 2.4% in the single-stamp comparison. Steal time is time the host hypervisor took away from this VM. The archive includes every visit and a sensitivity analysis split by the difference in steal time. Software-renderer contention prevents a clean estimate of the cost of adding one timestamp.

Nineteen games increased unpaced throughput. All eleven initial losses ran again with the initial order reversed. Bust-A-Groove, Crash Bandicoot, Grand Theft Auto, Harry Potter and Vib-Ribbon remained slower in the second aggregate. Only Crash lost all four visits. Each of those five also used more calling-thread CPU time in both comparisons. With the lighter completion probe, Bust-A-Groove, Tarzan, Nightmare Creatures 2 and Spider-Man still exceeded 16 ms at P95. Every game had a confirmed late field.

### Holding the core binary constant

A test frontend verified the embedded module byte for byte, substituted the selected scanout module at pipeline creation and changed only the corresponding dispatch width. It checked every display constant and output dimension. This test ran both shader choices inside each library. The core contains no runtime selection path.

| Fixed library, 21,600 fields per shader | Mean scanout, original → paired | Scenes with shorter scanout | Confirmed late, original → paired |
|---|---:|---:|---:|
| Packed cache | 1.191 → 1.053 ms | 26 | 910 → 1,319 |
| Paired release | 1.228 → 1.050 ms | 27 | 1,525 → 1,397 |

All eleven initial throughput losses showed shorter mean scanout in both fixed-library comparisons. The different directions of the deadline counts rule out a reliable claim of improved pacing from conversion alone.

Across the four Linux scheduling comparisons, each scene, audio mode and guest field position has eight observations per shader. Mark a position as recurring when at least four samples exceed 16 ms across at least three comparisons. There were 100 such positions with the original shader and 115 with the paired shader. Only 23 were common to both. Spider-Man accounted for 64 of the 115. Among its 284 overruns at those positions, 78 crossed the threshold before the scanout submission, 96 while queued, 34 within scanout and one on return alone. Another 75 occurred after submission with only the final timestamp available. These counts concern elapsed time measured from entry, independently of when the field was scheduled.

### Android replay and verification

The 30 Android windows split evenly between the 2-vCPU, 4 GiB and 4-vCPU, 6 GiB Android 15 guests. Each used CPU translation and SwiftShader, with the virtual display asleep. Both guests shared the host until one finished. Each throughput arm used a separate warm-up followed by 224 measured fields per game across both visits. Each scheduled arm covered another 224 fields per game. A queue marker gives an upper bound on readiness because the observer can run late. Android has no calibrated split between the beginning and end of scanout in this experiment.

Unpaced throughput increased in 23 scenes, with a median paired change of +10.12%. Median paced observations rose from 9.46 to 10.26 Hz. Both versions missed all 6,720 scheduled deadlines. The calling thread alone exceeded the nominal period in 6,635 control and 6,601 paired fields. Even eliminating scanout time would leave a substantial cost on this translated configuration. The two virtual machines cover different scenes, so their numbers cannot rank devices.

All seven initial Android losses were repeated with reversed starting order. Three remained slower in the retest aggregate. None lost on all four visits.

| Android game | Initial change | Retest change | Retest mean field increase | Retest calling-thread increase |
|---|---:|---:|---:|---:|
| Need for Speed 5 | −2.94% | −15.80% | 20.70 ms | 16.14 ms |
| Resident Evil 2 | −34.81% | −5.47% | 4.51 ms | 4.28 ms |
| Xenogears | −15.16% | −2.06% | 1.46 ms | 1.46 ms |

Calling-thread CPU includes driver work. Remaining wall time can include waits, preemption and other threads. In the primary 60 pairs the new library was faster in 15 of 18 with over two percentage points less host steal, 22 of 26 within two points and 7 of 16 with over two points more. The split is descriptive. All visits remain in the primary results. The two emulator host processes crashed on exit after guest power-off. Their data had been flushed before the shutdown requests and passed the complete coverage and signature checks.

### Additional checks on eight Linux outliers

The four misses of the primary completion P95 target and the five repeated throughput losses overlap in Bust-A-Groove. Each of these eight games ran four further pairs in alternating order with the updated library fixed. The test changed only scanout and dispatch width. The table gives paired minus original values across 1,440 scheduled fields per shader per game. Negative times indicate improvement. The steal column is a difference in percentage points.

| Scene | Mean scanout Δ ms | Mean queued Δ ms | Mean completion Δ ms | P95 completion Δ ms | Confirmed late Δ | Steal Δ |
|---|---:|---:|---:|---:|---:|---:|
| Bust-A-Groove | −0.259 | −1.562 | −1.319 | −4.039 | −73 | −1.63 |
| Crash Bandicoot | −0.319 | +0.591 | −0.107 | +0.232 | −44 | −1.14 |
| Tarzan | −0.260 | −1.086 | −1.411 | −5.454 | −75 | −0.59 |
| Grand Theft Auto | −0.048 | +0.311 | +0.769 | +1.738 | +35 | +1.27 |
| Harry Potter | −0.020 | +0.582 | +0.877 | +4.643 | +53 | +0.77 |
| Nightmare Creatures 2 | −0.147 | +0.630 | −0.825 | −5.001 | −33 | +0.06 |
| Spider-Man | −0.508 | −3.780 | −5.499 | −14.991 | −296 | −3.59 |
| Vib-Ribbon | −0.215 | +0.031 | −0.161 | −0.305 | 0 | −0.17 |

Mean scanout fell in all eight. The large reversal for Spider-Man coincided with less host steal. Grand Theft Auto and Harry Potter spent more time on the calling thread and waiting for scanout to begin. Earlier work can dominate the saving in pixel conversion. Next, measure CPU time before submission and distinguish shader execution in the earlier command stream from time the host took away from the software renderer. Preserve guest timing and use the same input schedule for every comparison.

Both releases passed 302 synthetic frames with regenerated executable fixtures. A stale composition fixture in an earlier scratch directory failed against the current control oracle. Regenerating the complete set in an empty directory fixed the mismatch. The paired library matched every rolling Linux image check across 10,800 fields. Every timed visit checked the final image, audio and serialized state. The four production Vulkan validation scenes and strict diagnostic tiers reported zero errors. The Metal fragment output stayed byte-identical. ARM64 target checks and static Rust archives cannot validate Apple linking, Metal execution or physical presentation.

## Packed cache and palette state on 17 December 2026

The [texture window renderer](#texture-window-preparation-on-17-december-2026) recalculated two properties for each sample. The command's clear count told the shader whether it could still use a previous cache entry and whether a subsequent clear would invalidate the resulting tag. For an indexed texture, another load located the command that selected the current palette.

The new [command format](../ps1-geometry-checkpoint.md#packing-the-texture-cache-state) puts these decisions in the Y address word. During list construction the CPU records the position of the last clear. When preparing each draw it knows whether a clear already occurred, whether one follows, whether the sample uses 4-bit line layout, and whether a later write requires a snapshot. The four flags occupy the same bits as in the transient last-sample record. The geometry prefix now reads consecutive words 10–12. The scratch tag format changes only inside the matching prefix and shade passes. The guest cache and save format are unchanged.

Both Vulkan prefix binaries lost two static header loads in the NDK disassembly. Previously a direct texture skipped the palette reference, so only one of those reads applied to every sample. The static check says nothing about physical memory transactions. The subgroup kernel decreased from 14,644 to 14,304 bytes and the workgroup fallback from 14,144 to 13,804. Both had the same address calculation as their respective controls.

RetroPal's `docs/measurements/ps1-tag-30.zip` contains both cumulative source patches against `a3d29a0`, disassemblies, release hashes and the offscreen measurements. Every comparison uses the same firmware, starting state and inputs within a scene. The mobile manifests cover the first 56 fields of each 180-field Linux replay, in two audio modes. The extra tests vary only the frontend or environment. No diagnostic mode ships in the core.

### Scheduled Mesa results

| Measure | Window control | Packed state |
|---|---:|---:|
| Wait calls before scanout | 180,088 | 180,088 |
| Mean time in these waits per field | 0.38 ms | 0.69 ms |
| Late returns | 4,080 | 7,165 |
| Late scanout with on-time return | 2,788 | 2,478 |
| Confirmed late in 43,200 fields | 6,868 | 9,643 |
| Late markers with on-time return and scanout | 396 | 340 |
| Uncertain scanout at the deadline | 1 | 0 |
| All observed misses | 7,265 | 9,983 |
| Mean completion from call entry | 11.56 ms | 13.25 ms |
| Completion P95 | 30.30 ms | 39.45 ms |
| Scenes with mean and P95 completion ≤16 ms | 9 | 8 |

The regression was concentrated in calls that returned late. A return can be late because it started late. The decline in additional scanout misses only covers fields where the return was on time. Eleven scenes improved, one was unchanged and 18 worsened. Contra and Suikoden II had more confirmed misses on all four visits. No scene improved on all four. Gran Turismo 2 had the largest increase at 582 additional missed deadlines. On the worst visit its calling-thread mean rose by 10.84 ms and the host steal reading increased from 5.97% to 16.83%.

The host-wide fraction of virtual CPU time lost to the hypervisor averaged 6.15% on control visits and 7.38% on updated visits. All visits are included. The following descriptive split was chosen after the primary experiment.

| Difference in steal per visit pair | Pairs | Confirmed late, control | Confirmed late, packed |
|---|---:|---:|---:|
| Control higher by more than two percentage points | 20 | 2,325 | 1,000 |
| Difference within two percentage points | 67 | 2,235 | 2,592 |
| Packed higher by more than two percentage points | 33 | 2,308 | 6,051 |

Host pressure and measured losses moved together. Even the middle group had more misses after packing. These counters cover the whole machine and cannot determine whether this change caused the difference.

### Repeating the scheduled comparison

After the Android tests, the host ran a separate 720 fields per game and build under the same Mesa probe. This time the scenes ran in order of the SHA-256 of each name to change the time at which each scene encountered host pressure. Builds alternated first position and reversed on the second visit. Guest field numbers and input events stayed fixed.

| Repeat measure | Window control | Packed state |
|---|---:|---:|
| Confirmed misses, original 25 of 18,000 fields | 1,833 | 1,800 |
| Confirmed misses, all 30 of 21,600 fields | 1,908 | 1,919 |
| Mean completion, all 30 | 9.58 ms | 9.43 ms |
| Completion P95, all 30 | 19.50 ms | 19.84 ms |
| Scenes with mean and P95 completion ≤16 ms | 14 | 17 |
| Mean host steal by visit | 4.04% | 4.26% |

Among 47 of the 60 pairs where steal differed by at most two percentage points, misses changed from 1,109 to 1,072. The two groups with a larger imbalance had opposite outcomes, with more misses for the build observing greater steal. These groups were defined before the repeat. Gran Turismo 2 changed from 372 to 186 confirmed misses and Contra from 18 to 8, reversing their primary direction. Suikoden II still increased from 22 to 34. The large first-run deterioration did not reproduce consistently. Neither scheduled comparison demonstrates a general pacing improvement.

### The effect of test-frontend waits

To compare image checks without changing guest speed or the release core, one extra unpaced frontend varied its video callback. It used the same image dimensions, queue, input, restore, audio checks and field counts in each case.

1. Read the final image of each pass and leave intermediate images unused.
2. Also wait for queue idle after each intermediate field.
3. Copy and check the image on every field, including queue idle, mapped-memory invalidation and conversion to the software oracle's pixels.

The last mode updates a rolling CRC after the call returns. The elapsed loop includes that check, while the call timing excludes it. These modes are test-only. A production frontend must still synchronize consumption and reuse of images it displays.

These unpaced measurements used two visits per build and callback policy for every scene. The throughput change is the median of paired per-scene changes in loop throughput. Timing columns show medians across games for the packed build. Wait and convert are mean time per field spent in those parts of the frontend callback. Conversion includes memory invalidation and delivery to the checker. P95 is the median of each game's P95 core call.

| Cloud runtime | Images checked | Throughput change | Faster scenes | Mean call | P95 call | Wait | Convert |
|---|---|---:|---:|---:|---:|---:|---:|
| Android | Last | −0.58% | 15 | 96.58 ms | 168.00 ms | 0.14 ms | 0.20 ms |
| Android | Last, wait each field | −5.33% | 9 | 115.12 ms | 203.00 ms | 10.04 ms | 0.19 ms |
| Android | All | −1.42% | 14 | 115.53 ms | 188.52 ms | 9.49 ms | 2.04 ms |
| Linux Mesa | Last | +3.21% | 18 | 6.33 ms | 10.81 ms | 0.03 ms | 0.004 ms |
| Linux Mesa | Last, wait each field | −0.56% | 14 | 8.37 ms | 13.43 ms | 2.53 ms | 0.005 ms |
| Linux Mesa | All | +1.35% | 19 | 9.08 ms | 13.63 ms | 2.75 ms | 0.12 ms |

The frontend waits exclude core fence waits. Differences between modes include changed overlap, CPU scheduling and queue depth. They do not isolate the cost of a copy. Of the ten repeated Android throughput losses, four persisted with the last image alone, seven with a wait each field, and six with every image checked. Digimon World and Metal Slug X lost in all three. With only the final image checked they took 2.44 ms and 0.05 ms more calling-thread time per field respectively. Of the eleven repeated Mesa losses, three, four and three persisted in those modes, with no common scene across all three.

### Same short windows with SwiftShader on Linux

The Linux host used the same SwiftShader driver manifest, 56-field windows and build order as the Android comparison. Each scene ran alone. The median paired throughput change was +0.54% with 17 of 30 faster. Paced observations changed from 33.12 to 33.96 fields/s at the median and from 5,796 to 5,688 late observations out of 6,720. Only PAL Vib-Ribbon met both unpaced 16 ms criteria with the update. It still missed one scheduled field.

The three scenes slower on all four Android visits were faster here. Contra gained 5.23%, FIFA 98 gained 3.71% and Mortal Kombat Special Forces gained 1.34%. This test changes the operating system, translation, binary target and concurrency together. It cannot identify which of these accounts for the difference.

### Texture work and fence delays

A separate detailed Mesa run recorded 21,600 fields per build. In both builds the same sequence of 183,156 dispatches ran across 70,680 work submissions. The 56,284 texture lookup dispatches covered 65,113,520 workgroups. The trace checks every dispatch in order at each replay position. These extra timestamp queries can change the timing of the queue.

| Time per field | Window control | Packed state |
|---|---:|---:|
| Mean lookup | 3.25 ms | 3.15 ms |
| Lookup P95 | 8.99 ms | 8.39 ms |
| Mean shade | 1.29 ms | 1.29 ms |
| Mean sum of dispatch intervals | 5.13 ms | 5.03 ms |
| Mean sum of command buffer intervals | 6.46 ms | 6.37 ms |
| Lookup share of dispatch time | 63.45% | 62.59% |

We used these workgroup counts to group the lighter probe's samples at the same positions. A zero immediately after texture work stays separate because the previous field may still be in flight. The two experiments cover the same positions four and two times respectively. The counts below measure confirmed late fields within each group.

| Lookup groups per field | Primary fields | Control | Packed | Repeat fields | Control | Packed |
|---|---:|---:|---:|---:|---:|---:|
| Zero, other | 2,560 | 68 | 61 | 1,280 | 13 | 16 |
| Zero after texture work | 6,048 | 316 | 364 | 3,024 | 46 | 62 |
| 1–2,048 | 6,808 | 960 | 1,245 | 3,404 | 271 | 242 |
| 2,049–4,096 | 15,800 | 2,272 | 3,225 | 7,900 | 838 | 637 |
| 4,097 and above | 11,984 | 3,252 | 4,748 | 5,992 | 740 | 962 |

The heaviest fields regressed in both experiments. Their completion P95 rose from 43.01 to 60.68 ms in the primary comparison and from 24.11 to 26.11 ms on repeat. Mean time waiting on core fences increased from 1.05 to 2.09 ms and from 0.19 to 0.32 ms respectively.

In the subset with host steal within two percentage points, those fields still had 1,104 versus 1,205 confirmed misses in 5,172 primary fields and 603 versus 626 in 4,798 repeat fields. Both builds made 32,704 corresponding waits in the primary subset and 30,580 on repeat. The number of fields spending more than 16 ms in these waits rose from 93 to 119 and from 7 to 32. All such fields missed. In the repeat subset completion P95 actually fell from 25.89 to 24.77 ms. A small number of long waits can matter even when a percentile improves. The association cannot establish whether a wait caused a miss or the queue was already behind.

### Which submission was holding the fence

An extra probe linked each waited handle to the most recent submission that used it, before the handle could be reused. The release binaries and replay order match the independent Mesa repeat. The observer stored the records in memory and printed them after each pass. It issued no extra Vulkan queries, waits or barriers. The submission sequence and fence dependencies matched across both releases and both visits at all 10,800 replay positions. The raw records are in `linkcheck/` inside the archive. The summaries are in `fence-links.csv`, `fence-heavy.csv` and `fence-visits.csv`.

| Waited submission | Calls per build | Control total | Packed total | Control calls over 1 ms | Packed calls over 1 ms |
|---|---:|---:|---:|---:|---:|
| Earlier scanout | 21,364 | 360.96 ms | 336.65 ms | 26 | 53 |
| One work submission, current field | 304 | 46.77 ms | 0.62 ms | 1 | 0 |
| One work submission, earlier field | 68,020 | 2,084.09 ms | 1,587.08 ms | 519 | 259 |
| Multiple work submissions | 356 | 81.25 ms | 39.73 ms | 1 | 2 |

Each build ran 21,600 scheduled fields. The largest wait category was a single earlier work submission. Work can include an edit or draw. The handle alone cannot identify the reason for the wait. Of the 259 waits above 1 ms in this category with the update, 254 started when their source field was already past its deadline and its scanout timestamp was still ahead. For 161 waits even the current field's deadline had passed. Only 16 waits in the entire category spanned the current deadline. These counts overlap. A scanout timestamp cannot identify exactly when an earlier draw finished or a fence signalled.

This separate measurement had 1,772 versus 1,744 confirmed misses and a completion P95 of 18.98 versus 19.62 ms. In the heaviest group, misses changed from 865 to 708 overall and from 221 to 290 on the subset with similar host steal. The update's direction still depends on which visits are compared. Even the same control binary changed from 837 to 935 misses between visits. These timing differences prevent a general claim of faster rendering.

### Where a sequence of misses starts

A sequence starts at the first confirmed miss of a pass or a confirmed miss immediately following an on-time field. A field that returns on time with an uncertain scanout would be ambiguous as a predecessor. None preceded a confirmed miss here. The late-return column includes fields where scanout also finished late. The two middle categories sum to the number of starts. The last column can overlap either category.

| Probe and build | Starts | Late return | Late scanout only | Continuing misses | Starts with over 1 ms of core waits |
|---|---:|---:|---:|---:|---:|
| Primary control | 2,124 | 551 | 1,573 | 4,744 | 5 |
| Primary packed | 1,949 | 603 | 1,346 | 7,694 | 20 |
| Repeat control | 648 | 138 | 510 | 1,260 | 2 |
| Repeat packed | 759 | 198 | 561 | 1,160 | 5 |
| Fence trace control | 721 | 187 | 534 | 1,051 | 2 |
| Fence trace packed | 638 | 163 | 475 | 1,106 | 2 |

The primary comparison had 175 fewer starts and 2,950 more continuing misses with packed metadata. Averages conceal the length of the late sequences. In all three updated samples, between 69% and 75% of starts involved an on-time return followed by late scanout. In the fence trace, 154 of the 475 scanout-only starts submitted scanout within 8 ms of entering the core. That still leaves earlier work in the queue, the scanout dispatch itself and host scheduling as possible causes.

### Which operation crossed the deadline

The existing detailed trace recorded the last work job and both scanout transitions. It also timestamped individual dispatches. This increased the observed miss count, so the breakdown below applies only to that instrumented run. The archive includes `first-late.csv` for the three lighter comparisons and `first-draw.csv` for the dispatch trace.

| First scanout-only miss | Control | Packed |
|---|---:|---:|
| Deadline between the two scanout stamps | 387 | 446 |
| Before scanout, following the last job or with no earlier job | 33 | 25 |
| Before the next job began | 32 | 35 |
| Within a texture lookup interval | 216 | 188 |
| Within a shade interval | 167 | 159 |
| Other dispatch intervals | 35 | 30 |
| Inside a work job outside the recorded dispatches | 190 | 192 |
| Calibration overlapped a boundary | 1 | 2 |
| Total | 1,061 | 1,077 |

The largest single interval was scanout. In 446 of 1,077 updated cases the first scanout stamp was on time and the second was late. At least 629 were already late at the first stamp. The intervals include scheduling and transitions. Counting a deadline inside an interval does not establish that the operation was slow or that removing it would recover the field.

The next experiment should use just the two scanout stamps and keep the existing one-stamp observer as its control. Compare elapsed scanout time and the time remaining at the first stamp for the same positions. If conversion time is significant, measure reading a packed VRAM word once for two adjacent 15-bit output pixels in Vulkan. Preserve odd offsets, wrapping, disabled display, 24-bit conversion and independent image ownership. Metal currently converts one pixel per fragment and needs separate validation. The queue can already be behind before a wait starts, so a longer queue could add latency. Workgroup counts here describe software-driver samples and never control the renderer.

### Verification limits

The subgroup and fallback shaders passed the Vulkan checks, including replay signatures for images, PCM and serialized state. The archive includes observed queue timing, not displayed frames. Both Android guests initially needed additional disk space. They completed the full set of runs on retry, then both QEMU processes faulted while exiting after shutdown acknowledgment. The audit checks all saved observations. Physical Android, iOS and native Metal execution remain unverified. The iOS builds are Rust static archives only.

## Texture window preparation on 17 December 2026

Each PS1 textured command fixes a texture page, window and bit depth for all its samples. The [list builder](../ps1-geometry-checkpoint.md#preparing-texture-window-addresses) now folds these into two unused header words. The prefix shader still handles the odd-lane sprite correction, palette indices, incoming cache hits and snapshot order. Both the subgroup and workgroup implementations read the same format. A command keeps its original guest flags. There are no new dispatches, copies or waits.

### Why measure texture lookup

The first experiment ran the [fragmented upload build](#fragmented-vram-uploads-on-17-december-2026) with two different probes on Linux Mesa. Each replay included 21,600 fields across 30 scenes. One probe timestamped scanout. The other also timestamped 70,680 work submissions and 183,156 dispatches. Both tracked queue calls and compared a calibrated device clock with the nominal guest deadline.

| Probe | Late return or late marker | Confirmed late return or scanout | Completion P95 |
|---|---:|---:|---:|
| Scanout stamps | 3,359 | 3,232 | 33.06 ms |
| Additional job and dispatch stamps | 6,802 | 6,694 | 56.76 ms |

Texture lookup took 3.78 ms per field out of 6.00 ms between dispatch timestamps, or 63.11%. It was the largest dispatch category in 29 scenes. Vib-Ribbon issued no texture lookup dispatches in its replay. The additional timestamps substantially altered throughput and pacing. Their intervals include software execution and scheduling. They locate work to investigate but cannot establish a phone GPU cost or predict the benefit of a shader change.

### Comparing the two implementations

RetroPal's `docs/measurements/ps1-window-30.zip` includes both cumulative patches against Obelisk `a3d29a0`, the unmodified control profile in `profile/`, fresh measurements and the scripts to rebuild the report. The main comparison uses release builds, identical states, firmware and inputs, and the previous geometry clock. Scheduled measurements honor the advertised rate of each field. The Linux frontend records a final scanout timestamp. The Android probes use an ordered queue marker. Neither measures physical display presentation.

### Which fields changed on Mesa

Four visits to the same 180-field window in each of two audio modes yielded 43,200 scheduled fields per build. Both builds made 180,088 wait calls before scanout. A confirmed miss means either the core returned late or the earliest plausible scanout completion exceeded its deadline. The observer can wake late after on-time completion. Clock calibration left one ambiguous case in the control and three in the update.

| All 30 scenes | Prior | Updated |
|---|---:|---:|
| Late return | 4,633 | 4,160 |
| On-time return, confirmed late scanout | 3,090 | 2,803 |
| Late marker only with on-time return and scanout | 362 | 318 |
| Late return or late marker, including ambiguous cases | 8,086 | 7,284 |
| Mean completion from call entry | 11.84 ms | 11.43 ms |
| Completion P95 | 29.61 ms | 28.31 ms |
| Scenes meeting 16 ms for mean and P95 completion | 7 | 8 |

For the original 25, confirmed misses fell from 7,432 to 6,575 in 36,000 fields. Completion P95 fell from 31.63 to 29.19 ms. Four of those 25 scenes met the 16 ms mean and P95 completion budget with each build.

The two comparisons separately recorded 3,885 → 3,575 and 3,838 → 3,388 confirmed misses. In total, 18 scenes improved and 12 got worse. Only FIFA 98 and Metal Slug X improved on all four visits. NBA Fastbreak and Vib-Ribbon regressed on all four. Vib-Ribbon never dispatched the changed shader, which limits what can be attributed to the shader itself. The largest rise came from Hercules, with 481 more misses. Its late returns rose from 204 to 747 while its additional scanout misses fell from 149 to 87. One Piece showed the opposite priority for further investigation. Its scanout misses after on-time returns rose from 105 to 199, and late returns rose from 14 to 32.

The table groups matching replay positions by the sum of 32-lane texture lookup workgroups from the independent profile. Padding can leave lanes unused. The second row isolates fields directly after textured work because earlier queue activity can still affect them.

| Lookup groups | Fields per build | Confirmed late, prior → updated | Completion P95, prior → updated |
|---|---:|---:|---:|
| None at this or the preceding position in the pass | 2,560 | 16 → 25 | 8.17 → 9.29 ms |
| None immediately after texture lookup | 6,048 | 173 → 116 | 8.14 → 6.58 ms |
| 1–2,048 | 6,808 | 1,617 → 1,226 | 32.12 → 27.13 ms |
| 2,049–4,096 | 15,800 | 2,748 → 2,414 | 26.94 → 23.88 ms |
| 4,097 or more | 11,984 | 3,169 → 3,182 | 39.01 → 39.49 ms |

In the highest group the average time inside a pre-scanout wait, summed per field, fell from 0.78 to 0.70 ms, while average calling-thread CPU time rose from 8.21 to 8.64 ms. The gain at lower workloads did not extend to this group. The archive retains each visit separately, including host scheduling counters. Neither workload size nor an aggregate timing difference alone establishes the cause.

### Isolating the CPU and shader work

The diagnostic core switches modes before replay. The baseline skips address encoding and uses the prior shader. The expanded mode writes both header words but leaves the old shader in place. The prepared mode uses those words in the updated shader. Only this diagnostic copy times the entire draw list preparation, from before the row and command passes through the final batch update. Counters are read at controlled context destruction. Each platform repeats each mode twice with reversed order and rotates the starting mode across games.

Android's SwiftShader selected subgroup lookup throughout. Each unpaced mode processed 3,791,084 textured commands in 19,096 list preparations across 6,720 fields. Each scheduled mode had the same textured command count across 19,080 preparations. The median share of unpaced call time spent preparing lists was 0.55%, 0.52% and 0.55% respectively. This makes a large direct cost for the two additional words unlikely. These measurements cannot exclude indirect changes to scheduling or code layout.

| Android diagnostic change | Median throughput Δ | Median paced rate Δ |
|---|---:|---:|
| Add header work, keep prior shader | +1.46% | −3.88% |
| Change shader, hold header work fixed | +1.80% | +4.49% |
| Change both | +3.41% | +6.76% |

The three scenes with lower release throughput in both comparisons showed different behavior when only the shader changed. Breath of Fire III gained 35.16% unpaced and lost 8.41% paced. Metal Gear Solid VR Missions lost 7.88% unpaced and gained 13.64% paced. Tekken 3 lost 24.50% unpaced and gained 5.10% paced. In the latter scene the calling thread used 127.5 → 186.2 ms and 141.8 → 167.2 ms in the two unpaced visits, against 122.4 → 117.1 ms and 103.2 → 96.5 ms in the two paced visits. These figures include QEMU, SwiftShader and observer overhead. The unpaced frontend synchronously checks each frame, while the paced frontend submits an ordered marker and checks the image at the end of each pass. Pacing, readback and host scheduling all vary between those two tests.

### Did the shader shorten execution?

The independent diagnostic on llvmpipe ran all 30 scenes with a final-image observer and no per-dispatch timestamp instrumentation. Adding only the header work changed median throughput by −1.58%. Switching only the shader changed it by −2.28%, with 13 gains. The two changes together produced a median of −7.57%. These are separate per-game medians and cannot be added. Entire draw list preparation averaged 82.74, 84.31 and 86.16 microseconds per unpaced field across the three modes.

A second diagnostic used detailed timestamps around dispatches in each of the two releases and three test modes. Every condition matched the control trace at every replay position, including the order, count and group sizes of all 183,156 dispatches per condition. Each ran 65,113,520 texture workgroups across 21,600 fields. Even a shorter shader can take longer to execute. The following times include scheduling and instrumentation.

| Build or diagnostic mode | Mean lookup per field | Lookup P95 | All dispatches, mean |
|---|---:|---:|---:|
| Prior release build | 3.15 ms | 7.96 ms | 4.97 ms |
| Updated release build | 3.28 ms | 9.04 ms | 5.10 ms |
| Baseline | 3.30 ms | 8.96 ms | 5.11 ms |
| Expanded | 3.15 ms | 8.03 ms | 4.96 ms |
| Prepared | 3.27 ms | 8.75 ms | 5.09 ms |

The prepared mode reduced mean lookup time in 14 of 29 scenes that issued texture work. Tekken 3 had the clearest overlap between the platforms. Its shader-only unpaced Linux throughput fell on both visits, by 15.58% combined. Its detailed mean lookup rose from 3.81 to 4.54 ms with preparation held fixed. Yet its main release comparison recorded 100 confirmed late completions against 115 previously. The observed changes depend on the test and do not establish a general reduction in shader time.

The single implementation retains the address preparation for further investigation. A next test can hold that calculation fixed and remove the extra command load for the cache-clear epoch. The texture lookup needs to distinguish initial, invalidated and final epochs. Any change must preserve incoming hits, final cache contents after invalidation, sprite correction and complete state signatures. Measure the same high-workload positions with both lighter and detailed probes. Separately, vary the frequency of image checks while holding scheduling fixed to test whether readback explains the conflicting software-driver rates. No title-dependent decision belongs in the renderer.

The archived output in RetroPal includes rolling image verification on 10,800 Linux fields, endpoint checks in both audio modes, fallback selection on all scenes and a separate report for the two Android guests. Both QEMU processes faulted during exit after acknowledging shutdown. The saved results were complete before shutdown. Android hardware, native Metal compilation, Apple-device execution and sustained gameplay remain unverified.

## Fragmented VRAM uploads on 17 December 2026

A partial update can be small in bytes but touch many rows. Previously, an edit above 64 row runs waited for all draw writers before the CPU could modify the shared VRAM buffer. The [new transfer path](../ps1-geometry-checkpoint.md#queuing-a-fragmented-edit) packs at most 64 KiB and 256 row runs in a retired draw slot. Only the specified destinations are overwritten. Vulkan keeps inline updates through 64 runs. Metal V2 can use a blit before compute or a separate command for staging. Initial upload, cache seeding, an occupied slot tail and larger edits retain the synchronized path. The renderer still preserves dirty neighbors before the CPU prepares a partial edit.

RetroPal's `docs/measurements/ps1-upload-30.zip` contains the previous [texture tile build](#sampled-texture-tiles-on-17-december-2026) and the revised build as cumulative source patches against `a3d29a0`. Both use the same guest firmware, controller timeline, restored state, geometry timing and shader code. Only the temporary diagnostic source copies contain switches. Open `results.html` or follow `methods.txt` to reproduce the tables from the recorded observations.

### How the work changed

Each instrumented build ran 30 scenes, two 180-field passes per scene. For every position, the paced release probes independently confirmed the count of queue submissions, wait calls and individual fence handles before scanout. A fence can already be signalled when the core enters the wait.

| Linux work across 10,800 fields | Prior | Updated |
|---|---:|---:|
| Uploads via the spare slot space | 0 | 222 |
| Waits for mapped writes during staging | 84 | 0 |
| Waits for mapped writes before draws | 140 | 2 |
| Resolves for CPU upload hazards | 176 | 176 |
| Waits for overlapping scanout readers | 564 | 358 |
| Draw slot reuse waits | 32,294 | 33,882 |
| Edit slot reuse waits | 106 | 280 |
| Scanout reuse waits | 10,118 | 10,324 |
| All core fence calls | 43,482 | 45,022 |
| Fence handles in those calls | 45,482 | 45,550 |
| Standalone edit submissions | 198 | 282 |
| Submissions before scanout | 35,256 | 35,340 |

The new path copied 1,231,744 bytes in 23,856 disjoint regions. Resident Evil 2 retained two mapping waits. Its largest measured edit was 153,600 bytes. The counts below refer to the full Linux traces. Android's 56-field prefix ends before Tarzan's first eligible edit.

| Scene | Packed uploads | Max bytes per edit in prior trace | Max runs | Android throughput Δ in same binary | Linux throughput Δ in same binary |
|---|---:|---:|---:|---:|---:|
| Contra | 82 | 8,832 | 140 | +7.64% | +8.66% |
| Hercules | 74 | 22,528 | 224 | −20.03% | −3.51% |
| Tarzan | 2 | 2,688 | 84 | Branch not reached | −13.10% |
| Dragon Ball Z | 50 | 6,912 | 73 | +2.06% | +7.93% |
| Marvel vs. Capcom | 14 | 9,216 | 96 | +27.11% | +15.92% |

These are paired diagnostics with the packing choice changed in one binary. On Android the branch was consulted in exactly the four predicted prefixes among 16 tested scenes. The two settings each got 224 unpaced and 224 paced fields. In the other 12, where the choice was never consulted, the median absolute throughput difference was 10.95%. The corresponding figure in 12 unaffected Linux controls was 6.05%. Each Linux diagnostic setting got 1,440 unpaced fields. The variation prevents treating individual changes as portable speedups.

### Time saved on the transfer field

The [calibrated observer](#matching-the-two-clocks) grouped the same replay positions across four visits to each release. Each transfer position previously had a mapped-write wait. “Next” excludes new transfers and never crosses a restore. The times cover all core fence calls in the indicated field. A confirmed miss is a late core return or a definitely late GPU completion.

| Position in the five affected scenes | Fields per build | Mean wait, ms | Mean call, ms | P95 completion, ms | Confirmed misses |
|---|---:|---:|---:|---:|---:|
| Transfer | 888 | 1.301 → 0.078 | 7.001 → 6.391 | 15.37 → 15.97 | 37 → 37 |
| Next | 872 | 0.002 → 0.037 | 3.825 → 4.185 | 10.14 → 12.41 | 13 → 26 |
| Other | 5,440 | 0.171 → 0.088 | 4.932 → 5.145 | 16.29 → 15.73 | 312 → 255 |

Across all 43,200 paced fields per build the number spending over 1 ms in core fence calls fell from 1,741 to 1,417. Mean wait fell from 0.360 to 0.334 ms, while P99 rose from 10.33 to 11.62 ms. Completion P95 rose from 24.74 to 25.53 ms. Observed misses rose from 4,952 to 5,268. The updated count includes 3,264 late returns, 1,762 definitely late scanouts after on-time returns, 241 late observer notifications for on-time results and one ambiguous scanout. These counts retain visits with high host load.

### Checking for delayed stalls

A separate 15-scene test reversed the order of four conditions on visit two. It selected the five scenes with packed transfers, any scene with at least 10% host CPU steal on a primary paced visit and any absolute change of at least five percentage points in confirmed misses. The table covers only the five scenes with transfers, with 720 fields per scene and condition. The release columns compare the actual binaries. The last two columns change the decision inside a single diagnostic binary.

| Follow-up on Linux | Prior | Updated | Mapping | Packed |
|---|---:|---:|---:|---:|
| Transfer fields, mean wait in ms | 1.236 | 0.094 | 1.460 | 0.010 |
| Transfer fields, confirmed misses out of 444 | 23 | 22 | 32 | 27 |
| Next fields, confirmed misses out of 436 | 18 | 11 | 17 | 21 |
| Other fields, confirmed misses out of 2,720 | 87 | 167 | 231 | 132 |

The transfer fields consistently spent less time in waits. Changes to pacing on subsequent fields varied by visit and build. Keep measuring the full sequence. A reduction in full-ring waits is insufficient evidence that a larger queue or a higher region limit would help.

### Recurring missed deadlines

Among 10,800 field and audio-callback positions, 168 were observed late in all four primary paced visits in the control and 116 in the updated build. Of these, 46 were common to both. Nightmare Creatures 2 accounted for 93 of the updated 116. In the corresponding 372 observations, 315 returns were late, another 54 had definitely late scanouts, and three had only late observations. In 135 fields the time to submit scanout exceeded a full period. In 122, the interval from submission to the completion stamp exceeded a period. These measurements can overlap. None of these positions had a packed upload.

### How much time is inside scanout?

A final follow-up stamped both scanout image transitions on Mesa. It ran the same 30 scenes twice per build with both audio callbacks, for 21,600 fields per build. These observations stay separate from the main comparison. The first timestamp follows the transition to general layout. The second follows the transition to shader-read layout. The interval can include dependencies and scheduling. It cannot isolate shader execution.

| Two-stamp follow-up | Prior | Updated |
|---|---:|---:|
| P95 entry to scanout submission, ms | 12.56 | 12.38 |
| P95 submission to first stamp, ms | 6.62 | 7.07 |
| P95 between stamps, ms | 2.65 | 2.59 |
| P95 entry to both return and completion, ms | 19.76 | 19.76 |
| Confirmed late return or scanout | 1,766 | 1,757 |
| Confirmed late GPU completions including late returns | 1,761 | 1,753 |
| First stamp already late | 1,351 | 1,416 |
| Deadline crossed between stamps | 409 | 336 |
| Ambiguous first stamp on a late completion | 1 | 1 |
| Interval between stamps longer than a guest period | 18 | 17 |

The first stamp was already late in 80.8% of confirmed late GPU completions on the updated build. Even among the 841 late completions with on-time returns, 504 were late at the first stamp. The individual P95 values cannot be added. The two-stamp comparison was much less sensitive to some of the earlier outliers. For example, Nightmare Creatures 2 had 82 confirmed misses in 720 updated fields here, compared with 1,058 in 1,440 in the primary test. Gran Turismo 2 went in the opposite direction, from 191 in 1,440 to 502 in 720. Host conditions and observer overhead can change between tests.

The next measurement should time work ahead of the first scanout transition. Separate the emulation thread's work up to the last draw submission, the queue delay before that draw starts, its compute passes, and the delay from its completion to scanout. Keep an observer-free comparison and retain the same guest deadlines. Use Vulkan and Metal devices to check whether the same delays exist on mobile GPUs. These results provide no basis for increasing the number of queued fields.

### Verification

The tests passed for the default GPU HAL (22), geometry GPU HAL (38) and PS1 geometry core (324 with 16 opt-in tests ignored). They include wrapped ranges, an untouched gap, a full 64 KiB transfer, the 256-run limit, fallback when live inputs occupy the slot tail, and comparison with inline transfers. The Vulkan probe verified 302 synthetic frames, with no validation diagnostics across nine game scenes in a separate check. All 30 rolling video references matched and the timing probes checked final images, audio, state and field counts.

Android execution used SwiftShader, Linux used llvmpipe. The Apple check covered ARM64 Rust archives and syntax of the changed Objective-C fragment against stand-in declarations. It could not check real Metal command encoding, timing or lifecycle behavior. Neither cloud run exercised presentation on a physical display. The replay evidence does not establish sustained 60 Hz gameplay.

## Sampled texture tiles on 17 December 2026

A textured draw can share a page with a destination without ever reading from a tile that was written. The [ordered geometry path](../ps1-geometry-checkpoint.md#testing-the-texture-tiles-a-draw-samples) now checks the sample addresses when the cheaper page test reports possible feedback. It includes the incoming command’s own destinations, uses the full CLUT range and preserves the existing whole-page cache snapshot decision. The check only does integer address arithmetic. Shaders, VRAM residency, submission order, the eight draw slots and guest timing are unchanged.

### Which waits went away?

A separate instrumented build labeled every Vulkan fence call by its caller. The table covers 10,800 fields per build, including both callback modes. Only calls inside the measured field are counted. Each check against the uninstrumented release matched submission, wait-call and fence-handle counts at the same guest field. A wait call can return immediately.

| Work before scanout | Prior | Updated |
|---|---:|---:|
| GPU submissions, including edits | 40,308 | 35,256 |
| Standalone primitive submissions | 3,192 | 0 |
| Ordered lists | 31,216 | 29,356 |
| Draw slot reuse waits | 37,284 | 32,294 |
| Edit slot reuse waits | 116 | 106 |
| Staging or draw upload mapping waits | 224 | 224 |
| Resolves for CPU upload hazards | 176 | 176 |
| Scanout image reuse waits | 10,118 | 10,118 |
| Scanout overlap before a mapped edit | 564 | 564 |
| All core fence calls | 48,482 | 43,482 |

There were no seed waits. The observed disappearance of standalone draws is specific to these windows. Genuine self-feedback still goes through the serial shader. A new test reads x = 960 and then x = 0 on a page wrapping from 1023 to zero. Additional tests cover both sides of a cache clear, fractional negative steps, multiple spans, window bits, sprite correction, bit depths and cache-line neighbors.

| Gameplay scene | Submissions | Fence calls | Mean time in fence calls per field on Mesa |
|---|---:|---:|---:|
| Contra - Legacy Of War | 1638 → 1278 | 1420 → 1060 | 0.387 → 0.657 ms |
| Digimon World (USA) | 1008 → 408 | 1348 → 748 | 0.008 → 0.012 ms |
| Dragon Ball Z - The Legend | 800 → 454 | 802 → 508 | 0.004 → 0.042 ms |
| NBA Fastbreak '98 (Europe) | 4308 → 832 | 4648 → 1172 | 2.506 → 0.054 ms |
| Tony Hawk's Pro Skater 2 (USA) | 1406 → 1140 | 1746 → 1480 | 0.154 → 0.050 ms |
| Xenogears (USA) (Disc 1) | 608 → 604 | 948 → 944 | 0.132 → 0.006 ms |

Twenty-four scenes had unchanged submission totals. The six with fewer submissions gained a median 9.27% unpaced throughput on Mesa and 2.80% on the two Android guests. The other 24 had median changes of +2.30% and +1.37%. These are paired changes by scene. The Android tests cover only the first 56 fields of each 180-field pass, so the two groups are defined by the Linux counts throughout.

### Calibrated completion

The test frontend used the [same two-clock method](#matching-the-two-clocks) as the preceding experiment, including the end timestamp and explicit host wait measurements. Every release replay used the same firmware, inputs, start state, disc and AV cadence for each game. Two sets of visits reversed the initial order. The table uses 43,200 fields per build. The deadline is the nominal end of the current guest field, including any delay starting it.

| Linux llvmpipe | Prior | Updated |
|---|---:|---:|
| Late call return | 1,701 | 2,034 |
| On-time return but definitely late scanout | 908 | 862 |
| On-time return and scanout, late observer | 144 | 155 |
| Late observer, ambiguous scanout | 2 | 1 |
| All observed misses | 2,755 | 3,052 |
| Mean time inside explicit waits per field | 0.199 ms | 0.295 ms |
| P99 time inside explicit waits per field | 5.43 ms | 9.17 ms |
| Fields spending over 1 ms in waits | 1,358 | 1,042 |
| Mean time to both return and scanout | 8.60 ms | 9.14 ms |
| P95 time to both return and scanout | 17.18 ms | 18.08 ms |
| Scenes within 16 ms on both mean and P95 | 20 | 21 |
| Scenes within 16.67 ms on both mean and P95 | 23 | 22 |

The two completion durations run from actual entry. They include driver work and host scheduling. The first set of visits had 718 → 672 definite misses. The second had 1,891 → 2,224. Every observation was retained. In the second set, host-wide steal reached 10% or more on at least one visit to Spider-Man, Tekken 3 and Tony Hawk’s Pro Skater 2. The guest host had less CPU time available during those observations. That alone cannot assign a cause to individual slowdowns.

NBA Fastbreak had 720 → 10 fields spending over 1 ms on explicit waits. The mean fell from 2.506 to 0.054 ms. Its definite misses changed from 50 to 47 out of 1,440 fields. Contra combined the last 111 spans with the preceding list on each field. It still reached the same 82 blocking staging operations over 360 traced fields, each involving eight outstanding fences. Its mean wait rose by 0.270 ms. Fewer waits alone do not establish a pacing improvement.

### Retesting slowdowns

All 13 Android and 12 Mesa throughput losses were repeated with the opposite initial order. Bust-A-Groove, Castlevania, Tarzan, Grand Theft Auto and Need for Speed 5 lost both comparisons on Android. Bust-A-Groove, Gran Turismo 2, Metal Gear Solid VR Missions and Suikoden II did so on Mesa. Castlevania was the only Android loss on all four visits. Its retest difference was −0.92%.

A separate Linux diagnostic used a single machine-code layout. The switch lived only in a scratch build. It either rejected every possible page conflict or used the new tile test. All eight distinct titles with repeated losses bypassed the decision entirely in these replays. Between runs of the same code, their measured changes ranged from −18.97% to +19.77%. Even four losses in four visits occurred with identical code. Host variation is large enough to obscure small changes. This finding does not establish the cause of differences between Android binaries.

| Scene reaching the check | Throughput change | Faster visits of four | Page P95 ms | Tile P95 ms |
|---|---:|---:|---:|---:|
| Contra - Legacy Of War | +16.30% | 4 | 14.85 | 8.97 |
| Digimon World (USA) | +22.41% | 3 | 12.85 | 9.66 |
| Dragon Ball Z - The Legend | +3.51% | 3 | 10.62 | 10.27 |
| NBA Fastbreak '98 (Europe) | +22.44% | 4 | 18.95 | 14.05 |
| Tony Hawk's Pro Skater 2 (USA) | -0.61% | 2 | 14.81 | 13.45 |
| Xenogears (USA) (Disc 1) | +11.86% | 3 | 8.66 | 8.19 |

The additional pacing test included all six changed scenes, the three with at least 10% host steal on a visit and any scene with a change of at least five percentage points in definite misses. Ten scenes met one or more criteria. Two visits per condition reversed order, for a further 720 fields per scene and condition. The diagnostic counts below compare the same test binary. Its rates are separate from the primary comparisons.

| Follow-up scene | Release definite misses | Same-binary definite misses | Same-binary ready P95 ms |
|---|---:|---:|---:|
| Contra - Legacy Of War | 49 → 77 | 35 → 12 | 14.78 → 12.12 |
| Digimon World (USA) | 11 → 16 | 7 → 19 | 10.51 → 11.79 |
| Dragon Ball Z - The Legend | 7 → 12 | 30 → 16 | 12.19 → 12.92 |
| Mortal Kombat - Special Forces | 71 → 223 | 137 → 48 | 40.43 → 17.18 |
| NBA Fastbreak '98 (Europe) | 22 → 73 | 74 → 26 | 23.33 → 16.05 |
| Nightmare Creatures 2 | 349 → 318 | 259 → 182 | 38.52 → 27.46 |
| Spider-Man (USA) | 255 → 332 | 154 → 319 | 28.14 → 34.56 |
| Tekken 3 (USA) | 116 → 36 | 67 → 63 | 17.75 → 18.70 |
| Tony Hawk's Pro Skater 2 (USA) | 78 → 41 | 45 → 40 | 16.78 → 16.42 |
| Xenogears (USA) (Disc 1) | 6 → 15 | 24 → 21 | 10.46 → 12.22 |

Across these ten selected scenes, the two releases recorded 964 → 1,143 definite misses. The single-binary diagnostic recorded 832 → 746. Even scenes that never entered the new code varied sharply. In NBA Fastbreak, all comparisons showed a large decrease in mean explicit wait time. In the release follow-up that fell from 2.46 to 0.14 ms even as the ready P95 rose from 17.00 to 42.15 ms. The change reduces work reliably. The evidence does not establish a consistent improvement in full-field pacing.

### Further work

The updated release’s field-level trace shows where to look next. In Contra, 236 of the 237 fields that spent over 1 ms on explicit waits also reached the staging fallback that waits for pending writers before a mapped upload. Across the 328 fields reaching that site, the mean total wait was 2.869 ms. The other 1,112 averaged 0.004 ms. In Marvel vs. Capcom, 55 of 56 fields with an equivalent mapped upload on draw submission exceeded 1 ms of waits. These are totals per field. The observer did not time the individual blocking call in isolation.

The next priority is to isolate expensive fields without relying on differences between unrelated host scheduling windows. Keep the scene, initial state and inputs fixed. For the subset with fewer submissions, compare time to submit, GPU queue delay, scanout and return on the same replay positions. Measure a bounded GPU-queued upload for the remaining full-queue staging waits, with special attention to aligned edits, mask checks, wrapped destinations and memory use. The renderer must still preserve unmodified neighbors, serialize real feedback and charge GPUSTAT from guest events. None of these changes requires eager writeback.

Linux checks passed for 20 default GPU tests, 36 geometry GPU tests, 324 PS1 core tests, 302 synthetic Vulkan frames and synchronization validation in ten scenes. The core suite skipped 16 opt-in host microbenchmarks. The development build reproduced the rolling video, final image, PCM and serialized-state references in all 30 Linux windows. Mobile checks used offscreen Android software Vulkan and Rust cross-builds for iOS. Real GPU execution, display pacing, audio continuity, thermal stability and context recovery under device load remain open.

## Calibrated scanout and fence observation on 16 December 2026

A Vulkan queue marker can be observed late even when the image was ready in time. This study replays the same [two releases](#subgroup-texture-lookup-on-16-december-2026) to measure that gap. The test frontend records the scanout submission, the end of the final image transition, the core return and the marker observed by a separate thread. No shipping code or guest timing changed.

### Matching the two clocks

Mesa llvmpipe exposed 64-bit timestamps with a 1 ns period and both the device and monotonic host domains of `VK_EXT_calibrated_timestamps`. SwiftShader lacked that extension. Only the direct Linux Mesa run contributes calibrated durations. The probe takes eight pairs of readings before and after each pass, keeping the lowest reported deviation at each end. In all 720 primary passes the two offsets were zero and the retained deviations were 1 ns. The classification includes both endpoint uncertainties plus an extra microsecond on either side. It assumes the offset remains in that interval during the pass.

The offscreen frontend intercepts the core’s Vulkan functions in a test process. It records timestamps in the existing command buffer. It reads the query pool after all the pass’s marker fences have retired. There is no added wait in the emulation loop. The scanout uses two image transitions, from undefined to general and then to shader read. The end mode stamps only the second transition. The span mode stamps both. Fence-only uses the same host hooks without device timestamps. The interval between stamps includes driver work and may reflect queue scheduling and dependencies.

The six combinations of release and probe rotated across games. The second visit reversed the order. Each visit used the same 180-field window twice with the two audio callback modes. All 129,600 calls matched the expected callback counts. Final image, audio and end-state hashes matched every run. These checks leave intermediate image readback out of the timed loop. Every pass includes its final synchronous image check.

### When was the field ready?

A miss means that the core returned late or the frontend observed the marker late. A late return takes priority. The remaining misses split into three groups. A late GPU means the earliest mapped scanout completion was after the deadline. A late observation means the latest mapped completion fit the deadline. The uncertainty group covers intervals that cross it. Each row uses 21,600 fields.

| Release and mode | Misses | Late return | Late GPU only | Late observation only | Uncertain | Call P95 ms | Ready P95 ms |
|---|---:|---:|---:|---:|---:|---:|---:|
| Previous, fence only | 1,789 | 928 | — | — | — | 12.01 | — |
| Current, fence only | 2,335 | 1,346 | — | — | — | 13.75 | — |
| Previous, end | 3,037 | 1,912 | 998 | 127 | 0 | 15.65 | 27.86 |
| Current, end | 1,769 | 925 | 740 | 103 | 1 | 11.76 | 18.80 |
| Previous, span | 3,323 | 1,855 | 1,371 | 97 | 0 | 15.78 | 32.15 |
| Current, span | 1,798 | 812 | 909 | 77 | 0 | 11.38 | 18.90 |

Ready P95 is the pooled 95th percentile from actual entry until both call return and calibrated scanout completion. The marker observer adds another interval. In the current end run, P95 for the time from the completion stamp to marker observation was 0.90 ms. That interval can include submission and queue execution of the marker, fence processing and CPU scheduling. Only one of the 103 late observations had the observer enter the fence wait after the deadline.

Of the current end run’s 925 late returns, 919 fields were already late when the core began submitting the scanout. Of the 1,665 definite late returns or completions, 312 would have fit a nominal guest period from actual entry. They missed the accumulated schedule because they started late. Of the 10,800 guest field and callback combinations, 101 missed on both visits after accounting for late observations and uncertainty. The separate span run had 909 late GPU completions with an on-time return. In 514 the first stamp was already past the deadline. In 395 the deadline fell between the stamps. The P95 of the span was 2.91 ms. The end and span results describe different visits.

### How robust is the comparison?

The direction changes with the probe. The subgroup path missed 546 more deadlines in the fence-only comparison and 1,268 fewer in the end comparison. A device query can affect the driver's execution, and virtual CPU time unavailable to this host ranged from 0.96% to 23.98% by visit. The data do not establish a stable speedup or a fixed cost for instrumentation. No observations were removed for host load. Per-scene timing and the retests are kept separately.

The follow-up selected the largest positive and negative changes in definite misses, the most late observations, the most repeated misses and the largest absolute changes between timing modes. Five scenes covered those six criteria. Each cell gives the change in misses between releases per 720 fields. Negative means fewer misses with the subgroup path.

| Scene | Fence only | Repeat | End | Repeat | Span | Repeat |
|---|---:|---:|---:|---:|---:|---:|
| One Piece Grand Battle | +147 | +33 | +117 | −121 | −328 | −4 |
| Contra | −123 | +3 | −327 | −3 | +191 | +46 |
| Breath of Fire III | +120 | +5 | −44 | −5 | −146 | +4 |
| Bust-A-Groove | −52 | +23 | −80 | −29 | −119 | −5 |
| Crash Bandicoot | +193 | +13 | −15 | −60 | −381 | −46 |

### Time in core fence calls

A second 30-scene test wrapped the Vulkan calls made through the core’s borrowed dispatch table. It measured the elapsed host time inside explicit fence waits and earlier queue submissions before scanout. The frontend marker thread and its final readback use separate entry points. The second visit reversed game order and build order. All 43,200 fields passed the same end-timestamp and output checks.

| Metric | Previous | Current |
|---|---:|---:|
| Scheduled fields | 21,600 | 21,600 |
| Fields with a wait call | 20,972 | 20,972 |
| Mean wait ms per field | 0.185 | 0.229 |
| Wait P95 ms | 0.035 | 0.049 |
| Wait P99 ms | 5.63 | 6.03 |
| Wait share of pre-submit time | 3.33% | 4.11% |
| Fields spending over 1 ms waiting | 731 | 795 |
| Late before scanout submission | 514 | 565 |
| Late after subtracting measured waits at fixed entry | 461 | 530 |
| Missed including the marker | 1,432 | 1,216 |

These durations sum the calls within a field, including grouped waits that retire several fences. The current core made 96,964 wait calls for 101,068 fences. A call may return immediately. The long tail makes the mean larger than the 95th percentile. The arithmetic subtraction leaves earlier start delays and queue dependencies unchanged. A real change to synchronization could also alter those delays.

With the subgroup path, the average 5.57 ms before submission included 0.229 ms in explicit waits and 0.037 ms submitting earlier work. Of the 565 already late submissions, 296 spent at most 0.1 ms in waits. On the other hand, 258 fields took longer than a full period to reach submission after entry. Subtracting explicit waits and earlier queue calls reduces that count to 138. Waiting matters for some long calls even though most missed submissions would still be late at the same start time. The remaining time includes guest execution, command preparation, driver work and scheduling.

### Which waits repeat?

The wait follow-up chose the three scenes with the most fields spending over 1 ms in explicit waits. It also included Digimon World, the only scene with more misses in all three primary configurations and the first wait test. The repeat reversed build order. Each visit had the same two 180-field passes. The last column counts positions over 1 ms on every visit at the same guest field and audio callback.

| Current release | First mean wait ms | Repeat mean wait ms | First fields over 1 ms / 720 | Repeat / 720 | All four / 360 |
|---|---:|---:|---:|---:|---:|
| NBA Fastbreak ’98 | 2.082 | 3.002 | 359 | 357 | 176 |
| Nightmare Creatures 2 | 3.076 | 2.246 | 216 | 228 | 0 |
| Contra | 0.559 | 0.553 | 114 | 111 | 17 |
| Digimon World | 0.138 | 0.314 | 4 | 15 | 0 |

Of the 795 long-wait fields on the current build in the first 30-scene wait test, 747 made at least six explicit wait calls. All 357 long-wait fields in the NBA Fastbreak retest made at least ten calls with a single fence per call. The earlier release also had 178 positions over 1 ms in all four visits. Contra’s 111 long-wait fields in the retest all included at least one grouped wait. In Digimon World the initial difference of 16 → 18 misses in the wait test reversed to 153 → 64 in the repeat.

The next experiment should associate each [Vulkan wait](../../crates/gpu-hal/src/vulkan/ps1.rs) with its trigger. Separate slot reuse, overlapping mapped uploads, cache seeds and CPU-visible [resolves](../../crates/obelisk-core-psx/src/devices/gpu.rs). Test whether queue-ordered work can be combined before the next true dependency. The count of single-fence calls alone cannot establish which waits are redundant. Keep the guest clock, VRAM read semantics and controlled context teardown intact.

## Subgroup texture lookup on 16 December 2026

### What made the packed row index slower?

The [previous experiment](#shade-flags-in-the-row-index-on-16-december-2026) saved header reads and lost throughput. To separate CPU work from shader time, a diagnostic build prepared each list both ways and timed the bin, texture prefix and shade passes separately. It used the same firmware, states, first 56 fields and two audio callback modes as the Android replay. Both Vulkan drivers ran directly on the Linux host. Each processed 10,104 lists from 3,360 fields across 30 games, including 313 lists with no texture prefix. The list shapes matched across drivers.

For each list the CPU comparison averaged 16 warm preparations per method. The shader comparison restored the input buffers before each of four executions, with both build orders. It verified the full 1 MiB of VRAM and persistent palette and texture cache after each run. It checked that the index addresses agreed and that the packed flags matched the command headers. These diagnostic copies and waits are confined to the test harness. The table gives per-game medians in ms per field for the packed renderer. The CPU delta is the median of paired changes. The last column uses sums of query durations across the entire corpus.

| Linux driver | CPU preparation | CPU Δ | Texture prefix | Ordered shade | Prefix share of GPU time |
|---|---:|---:|---:|---:|---:|
| SwiftShader | 0.0481 | +0.0047 | 22.668 | 6.636 | 75.00% |
| Mesa llvmpipe | 0.0501 | +0.0060 | 3.637 | 1.482 | 63.90% |

The extra CPU preparation took a few microseconds per field in this test. These timings leave the earlier Android losses unexplained. They identify a larger opportunity in texture lookup, which took longer than shading in 28 SwiftShader scenes and 29 Mesa scenes. The probes serialize submissions and reuse warm data. Those costs cannot be converted to real-time FPS.

### Exchanging keys without a workgroup barrier

The [new prefix kernel](../ps1-geometry-checkpoint.md#exchanging-adjacent-texture-keys) exchanges a cache key and a logical lane number with two neighbors. A ballot checks which lanes participate. Only a proven consecutive neighbor can suppress a redundant first-miss or last-sample update. At subgroup edges or with inactive or reordered lanes, extra candidates can reach the same atomic minimum or maximum. Additional snapshots may be written when sources overlap destinations. Dependencies between passes, the packed index, VRAM layout and guest clock are unchanged.

Vulkan checks compute subgroup support at context creation. Metal tries the SIMD-group version on iOS 13 or later with Apple GPU family 6 or newer. Both retain the prior workgroup shader as a fallback. The SPIR-V checks found one barrier in that shader and two shuffles and a ballot in the new one. A separate neighbor test checked 270,336 cases including partial and rearranged groups. The Linux drivers reported subgroup sizes of eight on Mesa and four on SwiftShader. Capability queries establish eligibility. There is no per-dispatch instrumentation in the release builds.

The second diagnostic compared the two prefix shaders using the same packed indices in 2,316 lists per driver across six scenes. VRAM and persistent cache contents matched. The first two columns give per-field query time for this stage. The three throughput columns are independent Linux Mesa release runs. Each pilot used both build orders. The warmed pilot started with the opposite order. The last column is a separate timestamp trace covering all draw work over the first 120 fields of both restored passes.

| Game | SwiftShader prefix ms | Mesa prefix ms | Pilot Δ | Warmed Δ | Main Linux Δ | Mesa draw ms |
|---|---:|---:|---:|---:|---:|---:|
| Tarzan | 34.58 → 19.80 | 7.42 → 6.28 | −11.23% | +37.92% | +6.68% | 6.54 → 5.03 |
| FIFA 98 | 16.85 → 10.62 | 3.57 → 3.34 | −7.46% | −29.51% | +12.04% | 5.66 → 6.40 |
| Grand Theft Auto | 6.46 → 3.66 | 0.85 → 0.66 | +16.84% | −2.29% | −1.06% | 1.17 → 1.65 |
| Marvel vs. Capcom | 49.18 → 25.35 | 9.20 → 7.41 | +24.05% | +31.31% | +23.69% | 7.49 → 7.81 |
| Nightmare Creatures 2 | 67.71 → 37.64 | 8.44 → 6.91 | +28.10% | −13.77% | +21.40% | 11.34 → 10.96 |
| Vib-Ribbon | 0 → 0 | 0 → 0 | +7.93% | +31.35% | +12.74% | 0.82 → 0.79 |

Vib-Ribbon did no prefix work in the 56-field window. Its varying throughput illustrates the uncertainty in attributing a change in whole-scene timing to one kernel. Guest counters agreed between the traced builds, including CPU instructions, DMA, exception counts, GTE waits, GPU status, sampled VRAM and audio counts. The release checks included 302 synthetic Vulkan frames and six scenes under Vulkan validation with no diagnostics.

### Native-rate deadlines

The fresh release comparison used the packed-index control and subgroup candidate on identical gameplay windows, firmware and inputs. Each build ran both orders and both audio callbacks. Linux Mesa ran 180 fields per pass and repeated the paced comparison with opposite initial order. The Android guests used the first 56 fields per pass. The schedule follows the guest AV rate including PAL. The probe counts a miss if either the call returns late or the queue marker is observed late. Marker observation includes thread scheduling.

| Configuration | Games | Fields per build | Control misses | Subgroup misses |
|---|---:|---:|---:|---:|
| Linux Mesa | 25 | 36,000 | 4,285 | 2,930 |
| Linux Mesa | 30 | 43,200 | 4,415 | 3,094 |
| Android SwiftShader | 25 | 5,600 | 5,600 | 5,600 |
| Android SwiftShader | 30 | 6,720 | 6,720 | 6,720 |

On Linux the first comparison improved from 1,541 to 774 misses. The reverse order improved from 2,874 to 2,320. Calls longer than a guest period accounted for 1,260 → 1,037 misses. Marker observations over a period when the call fit accounted for 2,684 → 1,499. Late starts accounted for 471 → 558. Calling-thread CPU time exceeded a period 684 → 798 times, overlapping those categories. Of 10,800 field and callback combinations, 77 → 9 missed on all four visits. Four did so in both builds. The number of recurring misses in Nightmare Creatures 2 fell from 59 to one.

The median paired change in unpaced throughput was +11.95% on Linux and +12.72% on Android. Linux mean and P95 both fit 16 ms in 27 scenes, up from 24. Android reached this target in none. The Android guests used SwiftShader under CPU translation, with a different 15-game set assigned to each configuration. Physical GPU execution and presentation remain open on both platforms. Linux verification matched rolling video, final image, audio and state in all 30 windows. Contra and Doom used the same incomplete-disc setting as before.

### Repeating deadline tests

Two games regressed in both Linux comparisons and ten improved twice. The retests include the two repeat regressions, the largest repeat gain and all five games that missed over 10% of their deadlines with the new build. Nightmare Creatures 2 met both selection rules for gains and missed deadlines. Each entry is the change in misses per 720 scheduled fields. A negative change is better. The follow-ups leave the primary totals intact.

| Scene | Main A | Main B | Follow-up A | Follow-up B |
|---|---:|---:|---:|---:|
| Crash Bandicoot | +10 | +47 | −8 | +3 |
| Resident Evil 2 | +10 | +11 | −7 | −7 |
| Nightmare Creatures 2 | −219 | −376 | −140 | −174 |
| Tony Hawk’s Pro Skater 2 | −8 | +193 | −297 | +21 |
| Need for Speed | −94 | +186 | −18 | −8 |
| Tekken 3 | −14 | −191 | +23 | +28 |
| Hercules | −34 | +36 | −40 | +89 |

Nightmare Creatures 2 improved in all four comparisons. None regressed in all four. Tony Hawk’s Pro Skater 2 and Need for Speed missed 494 and 442 deadlines in the two main comparisons, despite unpaced P95 times below 12 ms. In the second main comparison each had a run of over 120 consecutive late fields. The initial misses can carry forward as late starts. These results show why a fast mean or P95 alone cannot qualify presentation.

### Same driver and short windows outside Android

Running the same SwiftShader manifest directly on Linux kept the 56-field segments, warm-ups, audio modes and within-scene build orders. The Linux run used one replay at a time. All 30 improved in pooled throughput, with 29 winning both visits. Vib-Ribbon split its visits. The median paired change was +27.22% for the original 25 and +26.11% across 30. The 30-scene median rose from 28.31 to 35.52 fields/s and median P95 fell from 54.66 to 43.08 ms. Paced misses fell from 5,337 to 5,111 in 5,600 fields for the original games and from 6,128 to 5,802 in 6,720 overall. Only the PAL Vib-Ribbon scene met every deadline on the updated build. Those results also depend on operating system, binary target, host pressure and CPU translation.

The workload comparison matches the first 56 guest fields and callback modes on all three configurations to the independent stage captures. Both diagnostic drivers agreed on 2,720 positions with texture lookup, 182 with only untextured lists and 458 with no ordered list. Values below are pooled over the positions in each category. A field can still be affected by work queued earlier.

| Driver and group | Unpaced call mean ms | Unpaced call P95 ms | Paced readiness P95 ms |
|---|---:|---:|---:|
| Android, prefix | 150.62 → 138.33 | 284.59 → 304.22 | 343.43 → 262.97 |
| Android, no ordered list | 34.60 → 35.46 | 64.15 → 62.52 | 158.30 → 127.11 |
| Linux SwiftShader, prefix | 43.92 → 33.95 | 79.40 → 60.05 | 200.92 → 144.02 |
| Linux SwiftShader, no ordered list | 5.46 → 5.38 | 6.85 → 6.72 | 77.73 → 56.09 |
| Linux Mesa, prefix | 8.25 → 7.21 | 16.46 → 13.60 | 23.95 → 20.37 |
| Linux Mesa, no ordered list | 1.78 → 1.71 | 3.78 → 3.90 | 5.35 → 5.46 |

Readiness runs from actual call entry through both return and observed marker completion. The largest Linux improvement in mean call duration was in fields with texture lookup. Android had a longer unpaced tail in that same group. Its unpaced calls also include a synchronous image check. On both Android builds, even calls with no ordered list averaged more than twice the 60 Hz budget. These measurements cannot attribute all late fields to the prefix shader.

### Holding the binary constant

To separate shader choice from other differences between the two builds, the test frontend ran the previous release, the new binary with its workgroup fallback and that same binary with the subgroup kernel. The fallback test simulated a frontend without the Vulkan 1.1 properties query. The test checked each prefix module at creation using its size and CRC32. It did no per-draw logging. The three conditions used the same firmware, 180-field inputs, audio callbacks and release settings. The six games include all four with throughput losses in both an initial test and its follow-up on one platform, plus the scenes with the highest and lowest texture counts in the short diagnostic.

The unpaced tests covered all six orderings. The first two paced orders showed a burst of missed deadlines in Suikoden II, so the test added the remaining four orders for every selected scene. Each condition has 2,160 unpaced fields and 2,160 scheduled fields per game. Both checks matched final image, audio, state and Vulkan callback counts. The archive keeps the three opposite-order pairs separately.

| Scene | Subgroup vs previous rate | Subgroup vs fallback rate | Wins vs fallback | Previous misses | Fallback misses | Subgroup misses |
|---|---:|---:|---:|---:|---:|---:|
| Dragon Ball Z | −7.19% | −1.60% | 2/6 | 70 | 38 | 43 |
| Legend of Legaia | −5.42% | +8.88% | 4/6 | 77 | 57 | 29 |
| Nightmare Creatures 2 | +9.72% | +13.67% | 6/6 | 1,355 | 1,396 | 1,488 |
| Suikoden II | +13.08% | +24.72% | 5/6 | 111 | 188 | 251 |
| Vib-Ribbon | +5.10% | −9.93% | 0/6 | 60 | 38 | 53 |
| Xenogears | +5.84% | +0.05% | 3/6 | 23 | 44 | 65 |

Legend of Legaia lost all four unpaced comparisons in the original test and retest. When the binary stayed fixed, its subgroup version gained 8.88% over the fallback and missed fewer deadlines. The previous binary still ran faster unpaced. The data do not isolate the cause of that difference. Vib-Ribbon varied even though the diagnostic found no texture prefix in the first 56 fields and the 120-field trace recorded no list texels.

In Suikoden II the subgroup version missed 176, 39 and 36 deadlines in successive pairs, compared with 4, 92 and 92 for the fallback. The updated build won five of six unpaced visits. In Nightmare Creatures 2 it won all six unpaced visits but recorded more total misses than either other condition. Of its 1,488 misses, 985 were late marker observations when the call fit within a period. Different host conditions or the observer itself can contribute. The extra tests qualify the earlier gains and leave the sustained pacing target open.

The [calibrated replay](#calibrated-scanout-and-fence-observation-on-16-december-2026) separates scanout completion from observation of the marker. Further tests can time the final draw and identify individual CPU wait triggers. Retain identical workload orderings and the three conditions above. A release decision still needs actual presentation and audio measurements on Android Vulkan and iOS Metal at native cadence.

## Shade flags in the row index on 16 December 2026

This experiment starts from the [single-store shader](#one-store-for-covered-pairs-on-16-december-2026). The CPU writes five flags into the [existing index](../ps1-geometry-checkpoint.md#shade-flags-in-the-row-index). The ordered pass can skip the command header for opaque spans. A writable pair that needs blending requests the mode word. Both mobile backends use the same layout. Neither guest timing nor the cache-timed layout changes.

The optimized Vulkan shade program has two load sites for the row and header buffer, down from four. It still has one VRAM store site. In separate instrumented Linux runs, 171,840,768 lane visits would previously have requested three header words each. The new source requested a mode word for 19,389,400 blended pairs. That is 96.24% fewer logical header reads. The counts of empty, partial, full, textured, blended and mask-protected pairs matched the previous diagnostic in every scene. A driver may cache, combine or move these accesses. The counts do not measure bandwidth.

### Four-scene check

The initial pilot lost the first visit and won the second in each scene. The warmed pilot reversed the initial order and lost both visits in all four scenes. The independent timestamp trace covered the first 120 fields of each restored pass. The trace and throughput columns measure separate runs. Draw intervals include all timed draw work on Mesa. Driver scheduling and query handling can affect elapsed time.

| Game | Pilot throughput Δ | Warmed Δ | Main Linux Δ | Previous draw ms/field | Updated draw ms/field |
|---|---:|---:|---:|---:|---:|
| NBA Fastbreak ’98 | −13.37% | −12.54% | −7.9% | 8.72 | 9.41 |
| Nightmare Creatures 2 | −3.01% | −2.22% | +18.9% | 12.97 | 11.82 |
| One Piece Grand Battle | −9.59% | −14.52% | +3.6% | 11.64 | 10.29 |
| Vib-Ribbon | −10.57% | −25.81% | −4.2% | 1.00 | 0.78 |

Instruction, DMA, GTE wait, exception, GPUSTAT, VRAM sample, stereo count, CD and guest rate checks matched between builds in these traces. The host wait counter covers the fence call. The resolve interval includes that call and [collecting GPU timestamps](../../crates/gpu-hal/src/vulkan/ps1.rs). Enqueue time can include resolution. These intervals overlap.

### Native-rate deadlines

The paired ordinary releases used the same 30 controller timelines, firmware and states. Linux ran both build orders twice for each 180-field window and both audio callbacks. Android used both orders on the first 56 fields per callback. Each miss counts a late core return or a late queue marker once. Scheduling the marker observer also takes time. These are offscreen tests.

| Environment | Games | Fields per build | Previous misses | Updated misses |
|---|---:|---:|---:|---:|
| Linux Mesa | 25 | 36,000 | 4,596 | 5,001 |
| Linux Mesa | 30 | 43,200 | 4,832 | 5,235 |
| Android SwiftShader | 25 | 5,600 | 5,600 | 5,600 |
| Android SwiftShader | 30 | 6,720 | 6,720 | 6,720 |

For all 30 Linux games the call itself exceeded one period 1,319 → 1,285 times. The next category, a marker over one period when the call fit, increased from 2,842 to 3,254. Late starts accounted for the remaining 671 → 696. Of 10,800 identical guest field and callback combinations, 30 → 42 missed on every visit. Only ten did so on both builds. On Android, the calling thread alone exceeded the native period on 6,636 of the 6,720 updated calls. These results depend on software Vulkan and Android CPU translation.

The updated build ran slower on all four Android throughput visits in Contra, Tarzan, FIFA, Marvel vs. Capcom, Nightmare Creatures 2, Vib-Ribbon and Xenogears. Two of these games, Marvel vs. Capcom and Vib-Ribbon, had zero mode requests in the instrumented windows. A blend-heavy workload is therefore unnecessary for the loss to occur. Compare command preparation cost and shader execution separately before attributing the regressions to the new branch.

The Vulkan conformance probe checked 302 frames. Six validation workloads produced no diagnostics. The CPU encoding test covers both index layouts. A separate scalar checker exercised 393,216 command addresses, 262,144 coverage cases, 491,520 channel comparisons and 2,097,152 cache cases. The updated core passed all 30 rolling video, final image, audio and state checks on Linux. The Android guest evidence covers x86-64 SwiftShader. Metal and sustained phone performance remain unverified.

### Testing the largest repeatable pacing changes

Seven games had more late fields in both Linux runs. Eight had fewer in both. The follow-up selected the three largest increases and largest decrease in those groups. Each cell below is the change in missed fields per 720 scheduled fields. Negative values mean fewer misses. The two follow-ups used the same build orders as the two main comparisons.

| Game | Main A | Main B | Follow-up A | Follow-up B |
|---|---:|---:|---:|---:|
| Mortal Kombat Special Forces | +128 | +53 | +8 | −21 |
| Bust-A-Groove | +45 | +78 | +4 | −20 |
| Tekken 3 | +19 | +81 | −46 | −9 |
| Gran Turismo 2 | −53 | −59 | +28 | −61 |

No selected game kept the same direction in all four comparisons. The original observations remain in the main totals.

### Testing SwiftShader outside Android

Linux loaded the SwiftShader manifest recorded by the Android emulator on this host. The two Linux libraries used the same guest state, input sequence, callback order, 56-field windows, and within-scene build positions as the Android runs. Both had 112 warm-up fields, 224 timed fields and 224 separate scheduled fields per game. Linux ran one replay at a time. Changing the OS, CPU translation, core target and host load together prevents isolating any one of those effects.

For the original 25 games, median paired throughput changed by +0.26% and misses rose from 5,154 to 5,206 out of 5,600. For the full 30, median paired throughput fell 1.52% and misses rose from 5,886 to 5,924 out of 6,720. Of those 5,924 misses, 4,037 had a long core call, 1,866 had a late marker with a short call and 21 started too late. The calling thread alone took longer than a period on 17 fields, compared with 6,636 inside Android.

| Slower in all four Android visits | Direct SwiftShader throughput Δ | Direct previous P95 ms | Direct updated P95 ms | Direct misses before → after |
|---|---:|---:|---:|---:|
| Contra | +4.93% | 52.00 | 42.67 | 224 → 224 |
| Tarzan | −8.55% | 71.63 | 84.29 | 224 → 224 |
| FIFA 98 | −3.49% | 45.96 | 45.91 | 224 → 224 |
| Marvel vs. Capcom | −4.73% | 68.75 | 91.21 | 224 → 224 |
| Nightmare Creatures 2 | −1.89% | 83.61 | 87.16 | 224 → 224 |
| Vib-Ribbon | −8.78% | 11.29 | 15.49 | 5 → 0 |
| Xenogears | +7.79% | 49.37 | 40.51 | 120 → 128 |

Tarzan, Marvel vs. Capcom and Vib-Ribbon lost both direct SwiftShader throughput visits. Vib-Ribbon met its PAL schedule over the direct test. It missed all deadlines in Android. Compare the CPU cost of encoding each list with the cost of decoding the row flags in isolation. A useful first test would replay identical prepared draw lists through the two shaders without guest stepping or presentation. Keep the end-to-end, rolling video and native schedule checks alongside it.

RetroPal’s `docs/measurements/ps1-opaque-30.zip` includes source patches and the record of both builds. Search `paired.csv` for four-visit losses, `recurrence.csv` for deadlines missed on every visit, `paths.csv` for shader counters, `focus-pacing.csv` for pacing retests and `direct.csv` and `direct-paced.csv` for the SwiftShader follow-up.

## One store for covered pairs on 16 December 2026

The [ordered shade pass](../../crates/gpu-hal/shaders/ps1_geometry.glsl) now computes the check-mask value once per span, restricts blending to writable halves and sends all covered pairs to a common store. The optimized SPIR-V contains one VRAM store site, down from two. The prior stores were mutually exclusive. This change does not halve the number of writes. It changes how neighboring lanes reach the write.

The current ordinary release and its paired-mask control replayed the same 30 Linux gameplay windows, each with two visits and two restored 180-field audio passes per visit. The second paced comparison inverted both build orders. A field missed its deadline when either the call returned late or an observer recorded queue completion late. Guest timing never depends on these observations.

| Workload | Previous missed deadlines | Updated missed deadlines | Total fields per build |
|---|---:|---:|---:|
| Original 25 games, both comparisons | 3,633 | 3,169 | 36,000 |
| All 30, first comparison | 1,922 | 1,671 | 21,600 |
| All 30, reversed order | 2,146 | 1,919 | 21,600 |
| All 30, cloud Android | 6,720 | 6,720 | 6,720 |

The Android result uses two headless SwiftShader AVDs and the 56-field prefixes. Median unpaced throughput changed by +3.63% in Android and −1.61% in Linux. Both releases use the same compiler settings without profile training. Every scene still missed at least one paced deadline. These are short offscreen observations. No physical device or native Metal presentation was measured.

The independent Mesa timestamp runs below include the first 120 fields of each of four passes per build. Draw execution and fence waits can overlap with other work. The unpaced pilot also used four passes but ran without tracing. All guest counters checked in the trace agreed across builds.

| Window | GPU draw ms per field | Host wait ms per field | Unpaced pilot change |
|---|---:|---:|---:|
| Crash Bandicoot | 6.518 → 6.076 | 0.0070 → 0.0067 | +3.31% |
| Harry Potter | 5.471 → 6.308 | 0.0061 → 0.0068 | −4.63% |
| Nightmare Creatures 2 | 11.182 → 13.591 | 0.0110 → 0.0104 | +14.91% |
| Vib-Ribbon | 1.154 → 0.921 | 0.0036 → 0.0040 | −14.81% |

In a separate instrumented run over all 30 short windows, 150,984,198 of 187,979,672 covered pairs needed no destination read. Of 36,995,474 destination reads, 19,089,390 belonged to partially covered words. Only 91,988 covered pairs enabled a destination-mask check. That is 0.049% of the sample. It is important to test that behavior even when a particular gameplay window does not use it.

In both full comparisons, eight scenes improved and six lost more deadlines. Two additional comparisons repeated the three largest persistent increases and the largest persistent decrease. Across the four comparisons, One Piece went from 269 to 687 misses, Suikoden II from 235 to 317 and Mortal Kombat from 199 to 324. All three worsened in each comparison. Nightmare Creatures 2 went from 1,471 to 1,073 misses, improving three times. Each build ran 2,880 fields per selected scene. Keep these targeted observations out of the main totals.

The One Piece diagnostic contained 14,747,128 full pairs requiring no destination read and no blended pairs. NBA Fastbreak had 15,751,742 write-only pairs and lost all four unpaced Android visits. The next investigation should isolate work for fully opaque spans alongside a partial-coverage case. Vib-Ribbon’s 219,106 covered words all updated just one half in the short sample. Use the draw properties alone to choose rendering behavior.

RetroPal’s `docs/measurements/ps1-pairs-30.zip` contains the cumulative source patches, exact manifests, per-field observations and scripts. See `paths.csv` for the shader counters and `matched.csv` for the two Linux pacing comparisons. The original paired-mask investigation follows below.

## Deferred cache refills and packed blending on 16 December 2026

The controls come from RetroPal’s preceding lookup experiment. The [shared implementation](../ps1-geometry-checkpoint.md#deferring-a-texture-cache-refill) keeps ordered rendering on packed GPU VRAM. It checks the destination of every draw before allowing the final cache pass to read a page directly. Both halves of a packed word keep independent mask, coverage and semi-transparency decisions. The shader still applies the PS1’s original order and arithmetic. Guest GPU status, instruction count, DMA, audio, texture sample count and sampled VRAM agreed in the four traced scenes. RetroPal’s `docs/measurements/ps1-lines-30.zip` contains source patches, shader checks and the raw results.

### What changed on the GPU

A separate diagnostic build counted 326,754,440 covered texture samples across two 56-field passes in each of 30 scenes. Each run consists of consecutive samples of one cache line in a 32-lane group. Of 73,880,606 run endings, 73,663,394 needed no snapshot. The remaining 217,212 candidates overlapped a destination page in six scenes. Ultimately 1,949,970 refills used VRAM directly and 43,576 used saved words. FIFA accounted for 43,572 saved refills and NBA Fastbreak for four. Invalidated lines are included in the totals.

The new path avoided 147,326,788 32-bit snapshot stores. It skipped 73,663,394 sibling reads but added two VRAM reads per deferred refill, reducing shader VRAM reads by 69,763,454. These are logical accesses. The same changes can yield different timings on drivers with different caching and shader compilation.

### Draw times by scene

Each cell gives the previous and updated ordinary builds in milliseconds per field. The samples used Vulkan timestamps on Linux Mesa software rendering in a separate run, with 480 traced fields per build and scene. Host timers and GPU work can overlap. The draw GPU column includes the time between draw queue timestamps. The host wait alone does not measure the time spent drawing.

| Scene | Draw GPU | Host fence wait | Host enqueue |
|---|---:|---:|---:|
| FIFA 98 | 4.250 → 5.321 | 0.007 → 0.007 | 1.970 → 2.391 |
| Nightmare Creatures 2 | 12.128 → 11.125 | 0.011 → 0.010 | 7.101 → 6.934 |
| One Piece Grand Battle | 10.695 → 9.540 | 0.010 → 0.011 | 6.811 → 4.512 |
| Xenogears | 2.492 → 2.481 | 0.003 → 0.003 | 0.289 → 0.466 |

The biggest remaining snapshot workload was FIFA. Its Mesa draw interval increased. The trace does not isolate the cost of snapshots from the rest of the shader. A next experiment can compare the current page test with a finer test using the actual texture window and written tile rows. Any exclusion has to cover a whole aligned line, later destinations, horizontal wrap and all clear epochs.

With ahead-of-time profiles trained on eight scenes, the updated Linux build reached mean and P95 of 16 ms or less in 29 scenes. Spider-Man’s P95 was 16.217 ms. Calls above 16 ms fell from 216 to 178 out of 21,600. Median paired throughput changed by +0.008%. Ordinary release throughput changed by −3.45%. The two main comparisons are separate from the instrumented run.

### Throughput and missed deadlines after each shader change

A separate Linux Mesa comparison ran each ordinary release on all 30 gameplay windows. Each build made two visits in opposite order. Each visit restored the same state and input sequence for two 180-field passes. The unpaced runs verified the last image, audio and state. In the paced runs an independent observer marked the Vulkan queue at video handoff. The core returned without waiting for that marker. Deadlines follow the current AV rate, including PAL. A missed deadline means the call returned late or the helper observed the fence late. Host scheduling and earlier queue work affect the result.

| Shader stage | Median paired throughput change | Faster games | Misses / 21,600 | Misses in the original 25 / 18,000 |
|---|---:|---:|---:|---:|
| Previous lookup build | — | — | 1,607 | 1,546 |
| Deferred refill | +1.03% | 16 | 1,446 | 1,362 |
| Paired RGB555 blending | +1.96% | 17 | 1,118 | 1,029 |
| Paired coverage and mask selection | +4.44% | 18 | 1,468 | 1,296 |

Each change compares adjacent builds. The overall paired gain in this run was 0.68%. The table and the main release comparison were measured separately. A second test reversed the order of the final two builds. The extra missed deadlines persisted (2,054 → 2,347). Nine scenes had more misses in both tests and four had fewer in both. Nightmare Creatures 2 went from 162 to 234, then 182 to 480 of 720. Host CPU steal differed between visits. Keep the per-pixel behavior and check the cost of destination reads, coverage selection and divergent blending under the same queue load. Trace GPU time separately from the completion observer.

RetroPal’s archive contains `stage-changes.csv`, `recheck.csv` and the per-field data. In the main profile-guided test, all 30 Linux games met the 16.67 ms mean and P95 call limit. Every game missed at least one paced deadline. Across both cloud Android guests, 24 of 30 throughput comparisons improved but all 6,720 paced fields missed. Neither experiment measures physical display presentation.

### Emulator driver in isolation

The Android emulator’s SwiftShader Vulkan driver also runs directly on Linux. Two independent short comparisons used the same eight-scene profile recipe, two visits in opposite order per comparison and two 56-field passes per visit. The updated build was faster in all four visits for each scene. These results isolate the driver from the Android guest and its CPU translation. They cannot predict a phone’s frame rate.

| Scene | First comparison | Second comparison |
|---|---:|---:|
| FIFA 98 | +9.24% | +10.37% |
| Nightmare Creatures 2 | +7.27% | +7.55% |
| One Piece Grand Battle | +12.60% | +9.86% |
| Xenogears | +7.61% | +8.56% |

## Texture-cache alternatives and color preparation on 16 December 2026

The baseline is the ordered-upload build below. See RetroPal's `docs/measurements/ps1-lookup-30.zip` for the source, traces, workload counts and replays. The [lookup and ordered passes](../ps1-geometry-checkpoint.md#preparing-colors-and-preserving-stale-cache-hits) share one command list on Vulkan and Metal. No dispatch or CPU readback was added. The implementation preserves the packed 1 MiB VRAM, guest GPU clock, first miss per line and final cache contents.

### Where the work went

The instrumented Vulkan shader classified 326,754,440 samples across the two 56-field passes of all 30 short windows. Of these, 260,728,732 came after a cache clear, 37,850,030 had a different incoming tag, 28,168,714 matched the incoming tag and color, and 6,964 matched the tag but differed in color. All the different-color samples occurred in the FIFA 98 window. An earlier miss can still displace that line. The decision uses only hardware state and guest order.

The previous shader wrote a line index into `INPUTS` for all 66,025,708 pre-clear samples. The new shader writes an alternative only in the last case, saving 66,018,744 logical 32-bit stores in these windows. This is an algorithmic count. Physical bandwidth depends on compiler and device behavior.

A second diagnostic counted 279,488,894 modulated samples. In 205,546,444 of them the row had zero horizontal RGB gradient. The [batch builder](../../crates/gpu-hal/src/raster/ordered.rs) can supply a constant RGB triple only after checking the entire command. It keeps the original flags for guest timing and cache behavior. This is stricter than measuring a single flat row.

The prefix pass handles textured modulation and dither. Coverage survives quantization to black, and the shader preserves the mask bit independently. The ordered pass checks each packed pair for alternate colors together and retains the guest's blending and destination-mask rules. Untextured pairs share a gradient computation. A reference test covers an odd starting pixel, transparent and opaque black, a stale hit, and a conflicting cache tag. A separate calculation checked all 524,288 dither positions and 38,912 rounding and signed-limit cases.

### Timestamps and deadlines

The following means come from independent Mesa software Vulkan traces on the ordinary builds. Each build contributed 480 traced fields per game. Draw counts, sampled texel counts, readback volume, guest counters and output signatures agreed across each pair. GPU draw intervals and CPU waits can overlap.

| Gameplay window | GPU draw ms, previous → current | Host draw wait ms, previous → current |
|---|---:|---:|
| Castlevania | 5.39 → 4.51 | 0.003 → 0.004 |
| Contra | 5.59 → 4.39 | 0.012 → 0.026 |
| Marvel vs. Capcom | 6.76 → 6.67 | 0.076 → 0.056 |
| Nightmare Creatures 2 | 13.52 → 10.43 | 0.010 → 0.011 |

The independent 30-scene Linux comparison improved median paired throughput by 7.11% on ordinary builds and 7.51% with profile-guided optimization. The latter reduced calls over 16 ms from 875 to 461 of 21,600. Of those late calls, 81 exceeded 16 ms of calling-thread CPU time, up from 19. Scheduling, the probe and the driver can all affect these figures. The stricter mean and P95 check passed in 24 scenes, up from 23. The ordinary build passed 25, up from 22. For mobile emulator comparisons, retests and compiler diagnostics, see RetroPal's implementation progress report.

## Ordered narrow uploads and texture lookup on 15 December 2026

The next test starts from the queue changes below. See RetroPal's `docs/measurements/ps1-spans-30.zip` for the cumulative patches, probe code, signatures, traces and timing samples. The shipped core remains `a3d29a0`. The experiments run the interpreter with geometry timing.

A probe found that the six-pixel hazard below was the first row of a 45-row transfer. Handling only the final row left the earlier wait intact. The [ordered upload path](../ps1-geometry-checkpoint.md#cpu-uploads) now tests complete buffered rows up to 16 pixels wide with at most 512 pixels remaining. It uses untextured opaque spans only on an overlap with a pending destination tile. The renderer applies mask checks and preserves adjacent pixels on the GPU. This uses the existing queue and the existing guest transfer time. No new writeback runs per draw or per field.

The second change [records span boundaries](../../crates/gpu-hal/src/raster/ordered.rs) so consecutive texture spans use a bit count in the lookup shader. A separately instrumented CPU check reproduced the shader's mapping for all 326,754,440 sample indices against a linear walk. Of these, 326,005,808 (99.77%) used the direct path. Across the same 30 short replays, each with two 56-field passes, the narrow upload path handled 6,648 rows and 34,440 pixels. Castlevania and Xenogears were the two windows with qualifying uploads. The implementation checks command and VRAM state only.

### Synchronous diagnostics

Each pair below compares the previous and final ordinary builds on Mesa software Vulkan, with timestamp queries enabled. Every entry is a mean per traced field over 480 fields per build. The probe checked guest counters, GPUSTAT, video, PCM and serialized state. The combined series in `hazards.csv` is distinct from both preliminary trials.

| Scene | Draw lists, old → new | Download bytes, old → new | Host draw wait ms, old → new | GPU draw ms, old → new |
|---|---:|---:|---:|---:|
| Castlevania | 3.46 → 2.81 | 3,433 → 1,929 | 7.146 → 0.007 | 8.05 → 7.35 |
| Contra | 2.96 → 2.96 | 2,560 → 2,560 | 0.082 → 0.078 | 7.35 → 7.24 |
| Marvel vs. Capcom | 4.37 → 4.37 | 3,072 → 3,072 | 0.159 → 0.129 | 13.76 → 10.61 |
| Nightmare Creatures 2 | 5.93 → 5.93 | 4,096 → 4,096 | 0.018 → 0.023 | 20.19 → 18.11 |

In Castlevania, host time in enqueue rose from 0.13 to 4.61 ms and fence calls from 0.99 to 3.74 per field. Query collection can shift where a wait appears. The columns overlap, and the drop in the wait counter alone would overstate the gain. In the separate untraced measurements Castlevania gained 8.52% on ordinary builds and 0.14% with profile-guided optimization. Nightmare Creatures 2 still took 16.35 ms per field on average with the profiled build. In its instrumented run the GPU draw interval exceeded 16 ms even though the draw wait counter was close to zero.

### Whole set

On Linux, median paired throughput rose 6.93% on ordinary builds (21 of 30 faster) and 10.18% with matching profile-guided builds (24 of 30 faster). The latter reduced calls over 16 ms from 2,818 to 2,533 of 21,600, but increased late calls with more than 16 ms of calling-thread time from 223 to 411. The calling thread includes driver and probe work. The next investigation should distinguish shader work on dense lists from CPU and driver bursts. The tests leave hardware scheduling and thermal behavior on real phones open.

## Bounded uploads and draw list work on 15 December 2026

RetroPal's `docs/measurements/ps1-queue-30.zip` contains the input manifests, raw samples and cumulative patches against Obelisk `a3d29a0`. The main comparison uses one shared implementation across 30 gameplay scenes. The preceding word-load build is `before`. The new build is `latest`. The separately trained `guided` build uses the same Rust source as `latest`. Both are ahead-of-time builds of the interpreter.

The new geometry path [writes row anchors in place](../../crates/gpu-hal/src/raster/ordered.rs) and carries forward the already computed destination tiles. The final shader can run alone when a list has rows to shade and no texture, palette or invalidation effects. [Vulkan](../../crates/gpu-hal/src/vulkan/ps1.rs) can record a small aligned update behind pending GPU work. [Metal V2](../ps1-geometry-checkpoint.md#metal-scanout-lifetime) can queue a scanout behind the draw on the same queue. Mapped writes still synchronize with GPU users. A field boundary does not define the guest GPU busy duration.

In 60 paired 120-field samples the guest instruction counts, RAM waits, DMA, GPU status, sampled VRAM, CD activity and audio counts matched. Across 30 scenes the new path queued 493 updates totaling 1,156,224 bytes in nine games. It dispatched only shading for 781 of 20,956 ordered lists in eleven games. Those diagnostic timings overlapped other work. A separate paired comparison below ran with both AVDs stopped. Each row reports milliseconds per field across 480 traced fields per build.

| Scene | Draw fence wait, before → latest | Draw queue GPU stamps, before → latest | Total host retirement, before → latest |
|---|---:|---:|---:|
| Castlevania | 5.396 → 6.985 | 6.960 → 8.190 | 5.634 → 7.267 |
| Contra | 4.464 → 0.051 | 8.699 → 8.224 | 4.655 → 4.011 |
| Doom | 0.036 → 0.011 | 8.597 → 8.133 | 4.479 → 3.984 |
| Marvel vs. Capcom | 2.081 → 0.093 | 12.288 → 11.068 | 5.581 → 7.078 |

The host retirement timer includes the fence wait and reading draw timestamps. The GPU interval can overlap both host execution and other GPU work. The fall in fence time in Marvel vs. Capcom did not reduce total traced retirement time. A follow-up kept the draw stamps and skipped only reading their results. For Marvel vs. Capcom the host retirement time outside the fence wait fell from 7.902 ms to less than 0.001 ms. In Contra it fell from 4.688 ms to less than 0.001 ms. The measured fence wait itself rose in both cases. This is an observer effect in the profiled Mesa path. It cannot be counted as a speedup for a core running without profiling. Keep frame timing and GPU timestamp collection in separate passes.

A temporary probe found 110 pending draw overlaps in two 56-field Castlevania passes. Each was a six-pixel upload starting at (513, 257), with mask settings clear. All touched a 16-pixel row segment also covered by preceding spans. A smaller dirty map alone cannot exclude this hazard. The row map records coverage, not which individual pixels survived shading. Preserve adjacent pixels and guest mask behavior in any GPU-side subword edit.

Use the non-traced gameplay samples for throughput. Compared with the preceding build, current median paired throughput changed by +0.65% on Linux Mesa and +5.94% on software Android. Profile-guided builds changed it by +5.52% and +12.95% respectively. No sustained ARM device rates follow from these numbers. See the RetroPal implementation progress report for repeat visits and timing limits.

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
