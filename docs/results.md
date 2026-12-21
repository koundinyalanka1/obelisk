# PS2 optimization results

Measured [d7ab968](https://github.com/koundinyalanka1/obelisk/commit/d7ab9681da10d1058e26b9319610399dea457d29)
on 21 December 2026 against [c6b8dc8](https://github.com/koundinyalanka1/obelisk/commit/c6b8dc8c93815f36e7bc86f9ebb1961a41efa3a8).
The [plan](plan.md) describes the proposed design. The
[technical reference](README.md) describes the running code.

**The eight gameplay replays retained picture, audio, input and end-state
parity. Native cadence remains out of reach in this build.** Rates over
the long runs were **9.65–27.25 fields/s** on the M4 Pro.
The host runs reproduced the same 3,138 distinct pictures summed across
the eight scenes. See [paired timings](#paired-timings) for per-game changes
and [verification](#other-checks) for the limits of the tests.

All 16 pairs in the eight-game timing suite favored this build. The median gain across
games was **4.35%**, with per-game gains between **0.9% and 7.4%**.
Scheduler grants fell **16.3%** in separate profiling runs. The GPU
still handles only a small part of the retail workload.
The [implementation review](#implementation-review) separates the code
in this checkpoint from outstanding work in each stage.

## Gameplay measurements

### Paired timings

Each game ran back to back in baseline, candidate, candidate, baseline
order. The table reports the median of the two fields/s measurements
per build and the median p95 field time. The percent change uses the
unrounded medians of the rates printed by the probe. Fullmetal Alchemist
uses a longer window because the [initial implementation](#checking-the-slow-fields)
had slower heavy fields. The other games use the same 60-field window
as their first repeat tests.

| Game | Fields per run | Before | After | Change | Before p95 ms | After p95 ms |
|---|---:|---:|---:|---:|---:|---:|
| The Simpsons: Hit & Run | 60 | 9.40 | 9.66 | +2.7% | 118.73 | 115.89 |
| Robot Wars: Arenas of Destruction | 60 | 11.21 | 11.71 | +4.5% | 95.00 | 91.31 |
| GTA: Vice City | 60 | 17.93 | 19.01 | +6.0% | 81.91 | 81.23 |
| GTA: San Andreas | 60 | 22.59 | 23.61 | +4.5% | 92.19 | 89.38 |
| Dragon Ball Z: Budokai Tenkaichi 3 | 60 | 23.66 | 23.86 | +0.9% | 83.83 | 82.86 |
| Fullmetal Alchemist 3 | 180 | 23.15 | 24.86 | +7.4% | 76.85 | 71.02 |
| Tenchu: Wrath of Heaven | 60 | 23.38 | 24.37 | +4.2% | 43.95 | 42.72 |
| Naruto Shippuden: Ultimate Ninja 5 | 60 | 22.35 | 22.57 | +1.0% | 90.77 | 89.95 |

Median p95 decreased in all eight scenes. The small changes in Dragon
Ball Z and Naruto are close to run-to-run variation. Two pairs establish
the direction in these runs, with limited evidence about other sessions
or scenes. The largest gain came from correcting VU1 cache collisions
in Fullmetal Alchemist. Its p95 fell by about 5.8 ms.

### Longer runs

Each game ran alone on an Apple M4 Pro with the GS worker
and software scanout. Each row covers about ten seconds of **guest** time.
The measured interval includes emulation, sector requests, mixing and
scanout. Hashing, frontend presentation and physical audio playback are
outside it. A late field exceeded its regional deadline, about 16.68 ms
for NTSC and 20 ms for PAL. A distinct picture is a unique combination
of pixel count and scanout fingerprint in that run.

| Game | Target Hz | Fields/s | p50 ms | p95 ms | Late | Distinct / fields | Distinct/s |
|---|---:|---:|---:|---:|---:|---:|---:|
| The Simpsons: Hit & Run | 59.94 | 9.65 | 103.61 | 116.83 | 600 | 536 / 600 | 8.62 |
| Robot Wars: Arenas of Destruction | 50 | 11.53 | 86.82 | 93.33 | 500 | 500 / 500 | 11.53 |
| GTA: Vice City | 50 | 17.14 | 65.13 | 76.20 | 495 | 499 / 500 | 17.11 |
| GTA: San Andreas | 50 | 21.22 | 44.08 | 97.97 | 291 | 251 / 500 | 10.65 |
| Dragon Ball Z: Budokai Tenkaichi 3 | 59.94 | 21.45 | 5.62 | 120.05 | 300 | 300 / 600 | 10.72 |
| Fullmetal Alchemist 3 | 59.94 | 23.85 | 18.76 | 72.48 | 589 | 301 / 600 | 11.96 |
| Tenchu: Wrath of Heaven | 50 | 27.25 | 35.72 | 40.98 | 500 | 500 / 500 | 27.25 |
| Naruto Shippuden: Ultimate Ninja 5 | 50 | 23.76 | 3.20 | 88.78 | 250 | 251 / 500 | 11.93 |

The eight timed runs delivered 3,841,440 stereo frames at the guest's
48 kHz sample rate. Of those, 3,841,212 had a nonzero left or right
sample. **3,525 of 4,300 fields missed the guest deadline**. The earlier
baseline missed 3,545. These counts include repeated pictures. The PCM
comparison checks sample output. At these guest speeds, the core cannot
keep an audio device supplied at the nominal rate in real time.

### Full-length checks for possible regressions

The first long samples for Dragon Ball Z and Naruto were slightly
below the older rates of 21.63 and 23.88 fields/s respectively. Both
games ran again in both orders with identical input for the entire
sequence, including the changes in direction. These rows are recorded
as `final_long_pairs` in the [CSV](ps2-bench.csv).

| Game | Fields per run | Baseline fields/s | Final fields/s | Change | Baseline p95 ms | Final p95 ms | Late per run on both |
|---|---:|---:|---:|---:|---:|---:|---:|
| Dragon Ball Z | 600 | 21.305 | 21.335 | +0.14% | 121.09 | 120.61 | 300 |
| Naruto | 500 | 23.620 | 23.855 | +0.99% | 89.19 | 88.40 | 250 |

Dragon Ball Z was faster in one order and slower in the other. Treat
its full-length result as effectively unchanged. Naruto was slightly
faster in both orders. Neither game showed a repeatable throughput loss.

## Earlier measurements and diagnosis

The next tables document the first implementation at
[8734f38](https://github.com/koundinyalanka1/obelisk/commit/8734f3856d9b0e7f288beb3db093ce1536612ca9)
before the VU1 cache fix. The baseline was the same in both rounds. The first build
missed 3,398 of 4,300 deadlines in its long run. The final build missed
3,525. Fullmetal Alchemist accounts for 117 of that difference. Its
p95 fell from 77.42 to 72.48 ms while the number of fields over
16.68 ms rose from 472 to 589. These long passes were separate sessions. The paired tests
compare each build against the original baseline.

Both comparisons use fields per second with the same checkpoint, buttons,
sticks and firmware within each pair. The 40-field pass ran all eight
games with one binary before switching, in baseline, candidate,
candidate, baseline order. The 60-field repeat kept the two binaries
adjacent for each game and reversed order on successive pairs. Values
are the median rates for each build. Percentage changes use the unrounded
medians of the rates printed by the probe.

| Game | 40 baseline | 40 new | Change | 60 baseline | 60 new | Change |
|---|---:|---:|---:|---:|---:|---:|
| The Simpsons: Hit & Run | 8.89 | 8.36 | -6.0% | 9.02 | 9.04 | +0.3% |
| Robot Wars: Arenas of Destruction | 10.93 | 10.19 | -6.8% | 10.82 | 11.20 | +3.5% |
| GTA: Vice City | 17.21 | 18.30 | +6.3% | 17.81 | 19.00 | +6.7% |
| GTA: San Andreas | 22.84 | 22.83 | -0.1% | 21.80 | 22.26 | +2.1% |
| Dragon Ball Z: Budokai Tenkaichi 3 | 22.88 | 22.92 | +0.2% | 23.70 | 23.88 | +0.8% |
| Fullmetal Alchemist 3 | 20.30 | 20.62 | +1.6% | 20.79 | 21.29 | +2.4% |
| Tenchu: Wrath of Heaven | 22.77 | 24.02 | +5.4% | 23.30 | 24.52 | +5.2% |
| Naruto Shippuden: Ultimate Ninja 5 | 21.36 | 21.68 | +1.5% | 22.29 | 22.56 | +1.2% |

The candidate won all 32 of the 60-field pairs. The biggest gains were
in Vice City and Tenchu. The Simpsons improved by just 0.3%, small enough
to treat as effectively unchanged. The initial 40-field slowdowns in
The Simpsons and Robot Wars occurred in a pass where their candidate
rates fell to 7.63 and 9.07 fields/s respectively. The same binary reached
9.09 and 11.30 in the other pass. The four later pairs per game did
not reproduce the dip. The two comparisons have different lengths, so
a second check used the exact 40-field range.

### Checking the slow fields

The 40-field tests repeat the exact original range in adjacent pairs.
The Fullmetal Alchemist run extends the window to 180 fields because p95 had moved in the wrong direction.

| Game | Fields × pairs | Baseline fields/s | First build fields/s | Change | Baseline p95 ms | First build p95 ms |
|---|---:|---:|---:|---:|---:|---:|
| Fullmetal Alchemist 3 | 180 × 4 | 22.84 | 23.39 | +2.4% | 77.06 | 77.80 |
| The Simpsons: Hit & Run | 40 × 3 | 9.31 | 9.29 | -0.2% | 119.93 | 120.47 |
| Robot Wars: Arenas of Destruction | 40 × 3 | 11.24 | 11.63 | +3.5% | 95.88 | 93.86 |
| GTA: San Andreas | 40 × 3 | 23.60 | 24.20 | +2.5% | 91.73 | 91.58 |

Fullmetal Alchemist's first build delivered more fields per second, yet
all four 180-field pairs had a slower p95. One active field advanced
3,627,007 VU1 cycles while 553,737 scheduler grants were spent in
recognized EE waits. A host sample showed repeated VU dependency decoding.
VU1 routines spaced 4 KiB apart shared the same entries in a 512-entry
table. One entry per microinstruction pair eliminates this collision
and allows longer lookahead without trusting stale instructions. In the
same field after the fix, the EE still waited 4,757,962 ticks, now in
454,266 grants. The VU1 cycle count stayed at 3,627,007.

In a separate 60-field comparison, deferring EE writeback and counting
down to horizontal blank still left Fullmetal Alchemist at 80.09 ms p95
against 79.03 ms. Expanding the VU1 cache brought p95 to 72.86 ms
against 78.73 ms in the corresponding two-pair test. The test
`vu1_lookahead_keeps_all_four_code_banks_and_checks_rewrites` exercises
each bank, then overwrites a local instruction with XGKICK and requires
the lookahead to stop there.

[Individual timings](ps2-bench.csv) include both development rounds. The
`initial_` rows describe the first build. The `isolate_phasebeam`
candidate has deferred register writeback and the beam countdown.
`isolate_phasecache` adds the larger dependency table. The `final_`
series describe the final build. The long baseline and
candidate were recorded at different times. Use paired results to
judge speed changes.

## Correctness and regression fixes

The comparison uses one fixed gameplay checkpoint per game and the same
scripted controller events in both builds. Each long replay advances 500
PAL or 600 NTSC fields. The comparison run saves the machine before the
next field, then executes that extra field to complete the save command.
The timed run omits it. Eight end states matched **byte for byte**. The
[log comparator](../tests/bench-suite/compare_ps2.py) also matched the
ordered pad transactions, field numbers, region rates, pixel counts,
sample counts and both fingerprints including those eight extra records.
A fingerprint is a compact check. The Metal test separately compared
memory and pixels directly.

| Failure found during development | Cause and repair | Check that exposed it |
|---|---|---|
| Vice City produced the expected video and audio but a different IOP memory image | A status sample safe in a proven polling loop was also allowed in ordinary burst execution. `EeBus::wait_word` now handles polling independently. | The comparator catches the first difference in the failing 40-field save at byte 33,794,437. `wait_samples_do_not_extend_ordinary_mmio_bursts` checks that an ordinary load still yields. |
| Vice City and Fullmetal Alchemist diverged during longer EE bursts | Extending consecutive COP2 or unaligned transfers changed when the IOP observed a clock edge. The next transfer must be local, sequential, in the same page and inside the original observation window. | `adjacent_merge_operations_stop_at_the_original_iop_edge` exercises all eight clock phases. Both games passed the full state comparison. |
| Reset during a streamed DVD read failed in the C frontend probe | Boot metadata reads populated the sector window and hid the first guest read from the VFS callback. Only guest DVD requests now prime read-ahead. | `check_ps2` triggers a reentrant reset. The cancelled field must deliver neither video nor PCM. The following field must deliver the expected audio. |

These fixes apply to hardware conditions. No title, disc ID, GPU model or
host-specific timing table selects a workaround.

### Other checks

| Path | Result |
|---|---|
| Rust and C | `./scripts/build.sh check` passed including five core conformance runs. Formatting, Clippy and the default release build passed. The probes cover PS1 and PS2, including synthetic disc swaps, PAL/NTSC, CDVD, stereo and save/restore. |
| Focused tests | 54 R5900, 92 PS2 board, 86 GPU, 29 audio and 51 media tests passed. The R3000A instruction-pair suite passed 23 tests. Two opt-in tests across the audio and instruction-pair runs remained ignored. |
| Cross compilation | `./scripts/build.sh cross` type-checked the workspace and tests for 16 target triples. |
| Headless replays | 8/8 matched at the 40-field and 180-field state boundaries. All eight 80-field input and audio comparisons passed. The longer 4,300-field run found zero silent fields. |
| Release Libretro | Two 80-field runs per game delivered 1,280 video callbacks in all. The C harness checked input polling, dimensions, pictures, 48 kHz stereo, regional cadence and identical serialized end states after replay. |
| Local Android emulator | 8/8 passed on arm64-v8a with 16 KiB pages. Each 40-field sequence matched host picture, PCM and controller events. The read-only emulator used sparse disc inputs and shut down after temporary-file cleanup. |
| Apple M4 Pro Metal | 320/320 fields agreed on all 4 MiB of GS memory per field and 91,041,280 output pixels in total. 40 fields had pending commands at submission. The submitted record count rose from 4,520 to 4,540. |
| Synthetic shader cases | Two 17-record cases plus 1,031 and 4,096 records on a 64 × 64 target each produced zero differing VRAM bytes and zero differing pixels. |
| Public fixture | Afterglow from field 1,200 produced 40 distinct pictures and 32,032 stereo frames. Worker, serial and metrics builds agreed. |


## Implementation review

### 1. Field profiling

[FieldMetrics](../crates/obelisk-core-psx/src/ps2/mod.rs) records EE
grants, scalar work, exceptions, waits, vector cycles, kick stalls,
DMA service, VIF words, deferred IOP work, sound batches, movie blocks
and GS activity. [The frontend trace](../crates/obelisk-core-psx/src/playstation/trace.rs)
and [headless probe](../crates/obelisk-core-psx/examples/ps2_bringup.rs)
split draw-active and idle fields. The
[profiling recipe](README.md#attribute-field-costs) explains the units.
Host queue waits can overlap graphics work. Worker time cannot simply be
subtracted from field time to predict a GPU speedup. Per-device MMIO
exits, individual TLB misses, SIF packet counts and backend GPU timestamp
and fence attribution remain open.

Separate 40-field profiles per game compare the original algorithms
with counters enabled against the optimized code with the same counters.
Total grants fell **16.3%** across 320 fields. The bulk unpacker
handled **61,728,640 of 98,693,373** input words (62.5%).
Input word counts, VU cycles and draw counts agreed for every game.
Each row shows averages per field except for the bulk share, which is a
fraction of words. Worker and blocking times describe the new build.

| Scene | Grants before | Grants after | Change | Bulk UNPACK | Worker ms | Queue + drain ms |
|---|---:|---:|---:|---:|---:|---:|
| The Simpsons | 718,803 | 656,561 | -8.7% | 21.0% | 49.29 | 4.23 |
| Robot Wars | 530,954 | 439,461 | -17.2% | 98.4% | 42.30 | 9.38 |
| Vice City | 321,472 | 221,571 | -31.1% | 83.0% | 29.48 | 13.44 |
| San Andreas | 234,225 | 176,330 | -24.7% | 89.9% | 28.69 | 3.78 |
| Dragon Ball Z | 231,173 | 220,664 | -4.5% | 93.4% | 30.11 | 6.70 |
| Fullmetal Alchemist 3 | 436,105 | 296,511 | -32.0% | 58.8% | 20.79 | 4.48 |
| Tenchu | 259,216 | 234,353 | -9.6% | 55.9% | 26.80 | 3.97 |
| Naruto | 289,842 | 282,622 | -2.5% | 41.1% | 18.51 | 3.87 |

The next table separates fields by the presence of GS draws. Each percentile
uses the nearest rank. With only 20 or 40 observations in a group, p99 is
the observed maximum. Alternating cheap and expensive fields explain why
a low median can coexist with missed deadlines.

| Scene | Active / idle fields | Active p50 / p95 / p99 in ms | Idle p50 / p95 / p99 in ms |
|---|---:|---:|---:|
| The Simpsons | 40 / 0 | 105.28 / 118.29 / 119.75 | — |
| Robot Wars | 40 / 0 | 86.06 / 93.17 / 94.36 | — |
| Vice City | 40 / 0 | 52.32 / 67.96 / 70.97 | — |
| San Andreas | 20 / 20 | 68.12 / 90.45 / 90.48 | 4.13 / 12.33 / 17.75 |
| Dragon Ball Z | 20 / 20 | 82.55 / 83.71 / 83.89 | 2.81 / 2.92 / 2.93 |
| Fullmetal Alchemist 3 | 20 / 20 | 71.36 / 74.02 / 74.81 | 17.75 / 18.12 / 18.66 |
| Tenchu | 40 / 0 | 40.87 / 41.68 / 44.59 | — |
| Naruto | 20 / 20 | 86.36 / 92.40 / 95.68 | 2.77 / 2.93 / 2.94 |

The host recorded 5,956,910 draw events in these 320 fields. An event
may clip away, resolve on the CPU or reach dispatch. The submitted record
count in the separate Metal test cannot establish the fraction of pixels
rendered by compute.

### 2. Graphics Synthesizer

[Batch recording](../crates/gpu-hal/src/gs/batch.rs) holds up to 4,096
64-byte commands, previously 1,024. The [binning pass](../crates/gpu-hal/shaders/ps2_gs_bin.comp)
uses a stride based on the actual record count. Three 512-bit masks
track wrapped 8 KiB pages for color, depth and textures. Both directions
of a read/write conflict matter. A draw sampling an earlier target
must see the earlier writes. A later write to an earlier source must
wait until sampling has finished.

The [draw shader](../crates/gpu-hal/shaders/ps2_gs_draw.comp) and CPU
replay agree on the new constant-depth PSMZ32 and PSMZ24 cases, depth
comparisons, write masks and alpha-failure handling for eligible untextured
primitives. Integer Gouraud triangles require a power-of-two area up to
2²⁴. This keeps the weighted color numerator within 32 bits and lets the
integer quotient match the reference. Metal uses the same translated
shader. Aliased pitch, color/depth overlap or incompatible draws retain
ordered software rendering.

Assigning one invocation per screen pixel still allows more than one writer
to a 32-bit word. Two 16-bit destinations can share it. A color surface
and a depth surface can alias even with distinct screen coordinates.
Those cases need a different write strategy. Uploads, blits, general STQ
texturing, fog, interpolated depth, packed depth, line drawing, full
palette support and GPU-only feedback barriers remain outside this path.
The recoverable CPU image and graphics worker stay in use. The proposed
two context-loss policies and multiple asynchronous submission slots
are still open. The 99.5% residency criterion is unmet.

### 3. EE scheduling and DMA

The [wait detector](../crates/cpu-r5900/src/wait.rs) now saves only the
control-flow state and up to four modified GPR low halves. Its undo log
restores the CPU on early failure as well as success. A 16-entry PC
table requests a fresh proof. A conservative physical page filter drops
the active proof when DMA writes can change code or sampled data. A hash
collision forces a new proof. Polling resamples the watched values on
each grant. While the proof holds, the EE advances COP0 immediately
and delays register reconstruction until an observation or exit.
Counted loops stop before the comparison changes. Horizontal blank
uses a countdown that preserves the fractional beam position across
disc yields and video mode changes.

[Scheduler](../crates/obelisk-core-psx/src/ps2/scheduler.rs) grants and
[DMA](../crates/obelisk-core-psx/src/ps2/dmac.rs) service use bounded
groups for safe VIF1 payloads, GIF PATH3 including IMAGE, and scratchpad
transfers. Producer distance, live tag and address checks, FIFO state,
timer deadlines and device observation points restrict each grant.
GIF already supported IMAGE in short groups. The change expands the
provably safe window. Isolated vector execution can scan up to 128
cycles. The IOP can retire a local jump with a NOP delay slot while
committing a pending load. General simultaneous SIF/IPU batching and
unconditional 512–1,024 tick grants remain unsafe without tighter
synchronization. The data still shows far more than 15,000 turns per
field. Skipped ticks alone cannot establish a percentage of all spin
time.

### 4. EE interpreter

The [floating-point unit](../crates/cpu-r5900/src/float.rs) uses a
hardware double-precision square root on AArch64 with NEON and on
x86-64. Other targets use the portable implementation. Tests compare
packed roots and reciprocal roots across exponent and mantissa boundaries.
The [burst interpreter](../crates/cpu-r5900/src/lib.rs) reuses the fetch
translation within a 4 KiB page and groups eligible local operations
under the IOP guard described above.

The proposal overstates two costs. `Option<u128>` is a Rust value and
requires no heap allocation. The interpreter already has a keyed
translation cache and [vector MMI operations](../crates/cpu-r5900/src/mmi.rs).
Adding persistent host pointers requires explicit lifetime and invalidation
rules for reset, mapping changes, writes to code, DMA and state restore.
The proposed general decoded-page cache, persistent direct pointers and
a complete register-resident burst rewrite remain open. These tests do
not establish a 2× EE throughput improvement.

### 5. Vector units and VIF

[VU0 and VU1](../crates/cpu-r5900/src/vu.rs) validate cached dependencies
against the exact instruction pair. VU0 uses 512 entries for its 4 KiB
microprogram memory. VU1 uses 2,048 entries for its 16 KiB memory.
Each entry also contains register masks and timing metadata. On the
tested arm64 host the extra 1,536 VU1 entries cost 72 KiB. Neither the
cache nor these host-only counters enter the save format. The pipeline uses a rotating index for three pending stages,
with save order independent of the cursor. Sticky flags remain visible to
later code. Skipping their updates requires a proof across branches,
delay slots and pipeline stalls.

The proposed all-normal `f32` rule fails the repository's scalar oracle.
For `a = 1 + 2⁻²³` and `b = 1 − 2⁻²³`, the widened expression
`a × b − 1` gives `−2⁻⁴⁶`. Truncating the product toward zero to a
single-precision value first gives `−2⁻²⁴` after subtraction. Neither
input has an exceptional exponent. The regression test
`packed_square_roots_and_cancellation` preserves this example. AArch64
uses NEON for widening and packing, including sign, zero, saturation and
flag handling. Exponent 255 takes the extended-range path. Arithmetic
retains wide intermediates and leaves the caller's FPCR unchanged.

[Both VIF channels](../crates/obelisk-core-psx/src/ps2/vif.rs) can
expand unmasked interior quadwords for V2-32, V2-16, V3-32, V4-32,
V4-16, V4-8 and V4-5. The loop accounts for CL/WL gaps and retains
unused bits. Masked writes, fill cycles, mode effects and packet ends
still use word handling. No 3–5× speedup has been established.

### 6. Sound, movies and disc access

The [IOP](../crates/obelisk-core-psx/src/ps2/iop_bus.rs) accumulates
clocks toward 32 samples when both sound DMA channels and IRQ watches
are idle. Sound MMIO, DMA programming and scheduler exits force
synchronization. [SPU2](../crates/audio-spu/src/spu2.rs) preserves
sample ordering for voice state, effects and reverb. It publishes voice
addresses at block boundaries and when a voice stops.

The [IPU](../crates/obelisk-core-psx/src/ps2/ipu.rs) takes a DC shortcut
and pairs mirrored IDCT outputs using integer sums and differences.
Conversion reuses chroma terms. A test compares the result to the original
matrix on sparse, dense and extreme inputs. [Cooked DVD streams](../crates/obelisk-media/src/tracks.rs)
read up to 16 sectors, stop at the track end and retry a single sector
if speculative reading fails. Dedicated SIMD mixing and movie kernels,
and the proposed combined 2.2 ms device budget, remain unqualified.

### 7. Platform limits

The [build matrix](README.md#verify-a-build) checks compilation across
targets. Runtime evidence here covers the host, the tested Metal path
and an Android emulator. It cannot establish 15-minute mobile frame
pacing, thermal behavior, audio-device underruns, total application RSS,
zero warm-loop allocations, both context-loss policies or Vulkan
validation on the requested mobile GPU families. None of the measured
retail scenes meets the sustained native-rate target.

## Reproducing the comparison

Use the [replay procedure](README.md#ps2-procedure) with separate release
binaries built with `reference,ps2-debug`. Use the same firmware, disc,
checkpoint and input schedule for both. Run the two builds in both orders,
then use `reference,ps2-metrics` in a separate process to explain changes.
The [paired runner](README.md#compare-release-binaries) emits CSV after
checking both runs.
The public Afterglow fixture exercises the procedure. The eight commercial
discs, firmware, memory snapshots, traces and input captures stay local.

The following table describes the input schedule relative to each local
checkpoint. A held button with no release remains down until the end of
the short comparison. The stick value is in RX, RY, LX, LY byte order.
Tenchu also has an idle second pad connected.

| Game | Start field | Initial stick | Button mask | Press offset | Hold in fields |
|---|---:|---|---|---:|---:|
| The Simpsons | 6,960 | `80808000` | `4000` | 4 | 16 |
| Robot Wars | 9,600 | `80808000` | `4010` | 0 | Held |
| Vice City | 6,450 | Neutral | `4000` | 0 | Held |
| San Andreas | 6,000 | `80808000` | `8000` | 4 | 14 |
| Dragon Ball Z | 10,350 | Neutral | `8000` | 2 | 8 |
| Fullmetal Alchemist 3 | 7,200 | `80808000` | `4000` | 4 | 14 |
| Tenchu | 4,200 | `80808000` | `4000` | 4 | 11 |
| Naruto | 13,350 | `80808000` | `4000` | 4 | 14 |

For the long replay, define a unit as 60 NTSC fields or 50 PAL fields.
Center the stick at units 2, 5 and 8. Set it to `808080ff` at unit 3 and
`80808000` at unit 6. Repeat the button at units 3, 6 and 9 for the
listed duration. For a held button, release the initial press after two
units and each later press after half a unit.
