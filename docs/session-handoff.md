# Repository audit and delivery handoff · 7 December 2026

## Resume here

**Functional frontier: Phase 1H. Next emulation slice: 1I rectangle/sprite packets.** One JIT-less Libretro library executes BIOS-independent PS1 homebrew with guest GTE projection/lighting and software textured polygons. It identifies PS1/PS2 discs but refuses to boot them. PS2 execution, BIOS boot, controller/card protocols, real sound, save states and commercial-game qualification remain future work. Physical-device gate 0D remains deferred, not passed.

Read the [engineering contract](../AGENTS.md), [geometry checkpoint](ps1-geometry-checkpoint.md), and this handoff before implementing another slice. Agree on the exact Rust interfaces, bounded state, raw-output oracle and benchmark first. This audit did not authorize a new phase or redefine a gate.

## What was inspected and completed

The first-party audit covered all seven workspace crates, root configuration, roadmap documents, Rust tests, C release probes and fixture/verification scripts. Vendored dependencies and generated build output were not treated as unfinished application code. The empty host and quad directories are not workspace members or commitments to build a frontend. No Git metadata is available in this snapshot; a clean working tree or commit identity cannot be certified.

| Area | Implemented on disk | Evidence boundary |
|---|---|---|
| 0A / ABI | Pinned C layouts, 25 exports, shared-library lifecycle and refusal paths | C probes load actual default and diagnostic release libraries; not a shipped host |
| 0B / media | VFS-only bounded ISO/BIN/CUE/v5 CHD readers; executable-based console identification | Sector equivalence, large offsets and handle closure are exercised; accepted codec coverage is not exhaustive |
| 0C / rendering | Separate 4×4 software/Vulkan diagnostic; local-read, subpass and copy paths | Headless driver correctness, not PS1 acceleration or mobile presentation |
| 1A–1C | Direct EXE loader, R3000A, RAM map, raster/timers/IRQs, DMA2/DMA6 and image transfers | Synthetic guests, reset replay, raw readbacks; provisional device costs |
| 1D–1G | Flat/Gouraud polygons, direct/indexed textures, CLUT/cache behavior, modulation/dither/blending | Independent raw VRAM oracles and published console captures; incomplete GPU command/display set |
| 1H | COP2 integration, all documented GTE commands, bounded timing/transfer port | 1,150 register vectors, divider/hazard captures and projected/lit release guest; not exhaustive hardware timing |

### Maintenance completed in this session

- [Diagnostic execution](../crates/obelisk-core-psx/src/diagnostic.rs) now checks its load epoch across frontend callback boundaries. Unload, deinit or environment replacement during poll/input/video/audio cancels the remaining frame, including the single-sample audio loop. No frontend callback is made while holding the runtime lock.
- A static atomic running guard rejects recursive diagnostic frames and survives reentrant deinit/reload. It adds no frame allocation and does not change the public ABI.
- [Environment replacement](../crates/obelisk-core-psx/src/lib.rs) invalidates software diagnostics as well as hardware/PS1 sessions; another successful load/format negotiation is required. A cold core stays cold.
- Three [lifecycle regression tests](../crates/obelisk-core-psx/src/tests/lifecycle.rs) cover cancellation at all five callback stages, nested runs and subsequent recovery, and accepting/rejecting/absent replacement environments. Tests that mutate the exported singleton are serialized. Before the fix, the cancellation test observed poll/input/video/audio after poll-triggered unload instead of poll alone.
- The [Vulkan C matrix](../tests/bench-suite/vulkan_probe.c) now requests ordinary destroy/recreate and sparse-mask-change checks for each forced positive tier, not just automatic selection. A forced-local/default-device refusal case also recreates; it expects zero images rather than a fabricated successful frame.
- Verification instructions now explicitly include the Rust 1.88 C release probes and release-profile Clippy for benchmark modules. Historical checkpoint counts were retained as historical, not silently relabeled as fresh passes.

These are bounded lifecycle/coverage repairs. No GPU opcode, guest device, BIOS, frontend, JIT, achievement client or PS2 executor was added.

## Verification receipt

### macOS arm64 · 7 December 2026 (current host)

`scripts/build.sh all` ran from a clean tree (no `target/`) on macOS 27.2.1, Apple M4 Pro (arm64), with stable Rust/Cargo 1.100.1, Rust/Cargo 1.88.0 staged in `.tools/rustup-msrv`, Apple clang 21.0.0 and Python 3.14.6. `check`, `msrv` and `bench` passed; the script then stopped at `vulkan`, which is Linux-only, with exit status 2. The libraries are `.dylib` Mach-O arm64. No Rust source, test expectation or fixture changed to port the harness; only host detection, library naming and the `dlopen` link flag did.

| Check | Result |
|---|---|
| Formatting and Clippy | `cargo fmt --check`, warning-denied workspace/all-targets/all-features and release-profile PS1 checks passed on stable 1.100.1 |
| Stable workspace tests | **267 default / 276 all-feature passed**; four debug-visible benchmark tests ignored in each run |
| Rust 1.88 workspace tests | **276 all-feature passed** |
| C release probes | Default and diagnostic libraries passed on **both stable and 1.88**: ten layouts, seven media containers, sparse 4,294,973,440-byte VFS reads (14,375 bytes read), ABI lifecycle/refusal and the 1A–1H guest oracles with the same signatures, overlap pairs and 5,897-frame reset replays as the Linux run |
| Rust 1.88 ARM64 | All-feature `aarch64-linux-android` and `aarch64-apple-ios` checks passed; compile checks only |
| Ordinary release artifact | `target/release/libobelisk_psx_libretro.dylib` built |
| Serial release microbenchmarks | All six passed in one serial invocation; host timings only, e.g. 33.30 ns/RTPT, 4.19 ns/OTC entry, 2.08 µs/warm 32×32 textured quad |
| Platform packages | `scripts/package.sh apple android`: universal macOS, iOS, iOS Simulator, tvOS and Android arm64-v8a/armeabi-v7a/x86_64/x86 artifacts each export exactly the 25 `retro_*` functions, embed no host paths, use `@rpath`/`SONAME` identities, and (Android) align segments to 16 KiB with only `libc.so`/`libdl.so` dependencies |
| Cross type-check | `scripts/build.sh cross`: workspace and tests type-check for all 16 release triples, including 32-bit Android, Linux and Windows |
| iOS Simulator | iPhone 18 Pro, iOS 27.2: **267 default / 276 all-feature tests passed**; ten C/Rust layouts matched on the simulator; both release libraries passed the C probe with the same guest signatures, media sectors and sparse 4 GiB VFS reads |
| Android emulator | Android 16 (API 36) `sdk_gphone16k_arm64`, arm64-v8a, 16 KiB pages, NDK r30 building for API 21: **267 / 276 tests passed**; layouts matched; both release libraries passed the C probe, with the 4 GiB sparse fixture recreated on the device |
| Strict headless Vulkan, shader bytes | **Not run on this host.** The stage needs a Linux ICD; MoltenVK requires portability enumeration that the test frontend does not request (see [building](building.md#vulkan-sdk)) |

An Apple Silicon desktop is ARM64 but is not a mobile device, and simulators and emulators are not physical devices: these runs are not 0D evidence and say nothing about mobile pacing, RSS, thermals or GPU behavior. **Not run here:** Linux and Windows linking (no cross linker installed; type-check only), 32-bit execution (the emulator image is 64-bit only), tvOS execution (no tvOS Simulator runtime), x86_64 macOS execution (no Rosetta), physical phones, and any frontend session.

### x86_64 Linux · 7 December 2026 (earlier host)

These runs used x86_64 Linux (Ubuntu 26.04.1), stable Rust/Cargo 1.99.1, staged Rust/Cargo 1.88.0, GCC 15.2.0 and Python 3.14.4. Historical 1H evidence remains in the [geometry checkpoint](ps1-geometry-checkpoint.md#evidence-and-limits--7-december-2026), separate from these results.

| Check | This session's result |
|---|---|
| Formatting | `cargo fmt --all -- --check` passed |
| Clippy | Warning-denied workspace/all-targets/all-features and release-profile PS1 test checks passed |
| Stable workspace tests | **267 default / 276 all-feature passed**; four debug-visible benchmark tests ignored in each run |
| Rust 1.88 workspace tests | **276 all-feature passed** on retry in fresh build storage |
| Ordinary release artifact | Default shared library built successfully on stable |
| Rust 1.88 ARM64 | All-feature Android and iOS target checks passed; compile checks only |
| C release probes | Default and diagnostic libraries passed on **both stable and 1.88**, including ten layouts, ABI lifecycle/media/refusal and 1A–1H guest oracles |
| Strict headless Vulkan | `--require-local` passed on llvmpipe/Mesa 26.0.8, Vulkan 1.4.335; all three tiers matched the software image with **zero Vulkan/synchronization validation errors**. Forced-tier recreation and forced-local refusal/recreation passed |
| Shader byte check | All five checked-in modules matched regenerated bytes using glslang 16.2.0 / SPIRV-Tools 2026.1; unchanged inputs/script were byte-compared before the retry |
| Serial release microbenchmarks | All six passed in two serial invocations on Ryzen 5 PRO 7540U / x86_64 Linux / Rust 1.99.1; logs retain individual host timings, not a mobile/game-performance claim |

The 1,150 GTE vectors are inside one test, not 1,150 additional tests. Both feature configurations retained zero calling-thread Rust allocations in the warmed PS1 workload; the diagnostic warmed-frame check also passed. The new cancellation/re-entry tests are Rust tests calling the exported entrypoints, not added scenarios in the C ABI harness.

The session transcripts were temporary build output and were deleted with `target/`; this table is the durable record. It does not replace a release manifest. No Git revision is available, and the temporary libraries loaded by the C probes are not the separately built ordinary artifact. Final formatting and editor diagnostics were clean; local roadmap links and anchors were checked. To repeat these checks, run `scripts/build.sh check msrv bench` on macOS, or `scripts/build.sh all` on Linux, after staging the prerequisites in [building](building.md).

**Environment interruptions:** on that host's mounted workspace filesystem, the first 1.88 build failed while removing an archive scratch directory; a fresh target directory passed. The shader check compiled all five modules, but cleanup of its workspace-local temporary directory hit the same permission error. Its full command was therefore not counted as passed; the successful retry used byte-identical shader inputs and the unchanged script staged under the system temporary directory. The script has since been changed to compile into the system temporary directory and copy results back. No test expectation or shader byte was changed to bypass these failures.

**Not run / not claimed:** physical devices, independently maintained frontend sessions, BIOS/commercial-game boot, total process RSS/thermal qualification, and unannounced Vulkan reset. Existing desktop passes do not complete 0D or 1P and do not qualify the additional codec families listed below.

## Open qualification and infrastructure debt

1. **CHD codec coverage:** project positive compressed fixtures exercise DEFLATE `zlib`/`cdzl`; accepted LZMA/Huffman/FLAC and other supported CD variants need explicit small, legally redistributable fixtures. Check sector equivalence, hunk transitions, CRC rejection, bounded reads and close-on-error per codec. Do not confuse a dependency's decoder availability with this project's release qualification.
2. **Vulkan unannounced reset:** ordinary destroy/recreate is not reset without a preceding destroy callback. Add an instrumented stale-device test before claiming that path was exercised; prove no retired-device calls occur. No physical tile-residency claim is warranted.
3. **Evidence identity:** add optional durable reports for release probes containing source/tree identity, toolchains, library and fixture hashes, scenario outcomes and logs. Temporary probe libraries are distinct from the ordinary release artifact. Keep source verification and artifact certification separate.
4. **Fixture integrity:** the GTE corpus has documented hashes and a conversion tool, but routine verification does not enforce its digest. Add offline corpus integrity checking and immutable upstream source provenance without making production builds depend on Python or the network.
5. **Allocation scope:** existing counters measure calling-thread Rust allocations for warmed test workloads, not C-loaded library/driver/frontend allocations or total process RSS. Future streaming must include CHD hunk misses, not just resident homebrew.
6. **GPU/timing limits:** E1 draw-to-display behavior is retained/reported but not enforced; scanout is fixed RGB555-to-XRGB8888. FIFO pipeline, overlapping self-texturing, cached/uncached CPU timing, peripheral/bus latency, and unmeasured GTE operand/output collisions remain unqualified. Assign them to the designs below rather than silently treating successful homebrew as full hardware behavior.

## Remaining PS1 delivery contracts

The [1I–1P engineering table](../AGENTS.md#remaining-ps1-work-in-proposed-delivery-order) remains the ordered implementation roadmap. Close these decisions before each slice:

| Slice | Bounded work and interface decisions | Required acceptance / stop condition |
|---|---|---|
| **1I-a: rectangles/sprites** | GP0 `60h..7Fh`; fixed packet state for opcode/color, XY, optional UV/CLUT and optional size; reuse established sampler/composition only where rectangle semantics agree | Variable/1×1/8×8/16×16 raw GPUREAD oracles, clipping/offset/UV wrap, odd sizes, flips, transparent/STP/mask cases, parser reset at every prefix and packets split across DMA nodes; agree capture provenance and submission-only benchmark before coding |
| **1I-b: other GPU commands** | Lines/polylines and terminators; overlap-aware VRAM copy; GPUREAD info; GPU IRQ1 | Raw capture comparisons, malformed/incomplete packet behavior, command reset, DMA readiness and IRQ acknowledgement; qualify FIFO/self-texturing separately |
| **1I-c: display/timing** | Resolution/ranges, PAL/interlace, 24-bit scanout, draw-to-display and texture-disable semantics; bounded maximum buffers; raster/timers/audio and standard AV notifications change together | Mid-session mode switches, byte/pitch correctness, field parity, blanking/IRQ traces, audio totals and reset; explicitly defer unsupported modes rather than accepting them as implemented |
| **1J: firmware/CPU/bus** | User BIOS through system directory/VFS, read-only 512 KiB ROM and reset vector; direct EXE stays BIOS-free. Define BIOS selection/region mismatch, firmware-only load versus diagnostic no-game, cache/memory-control behavior | Synthetic ROM reset/exception tests, missing/truncated firmware refusal, real BIOS first unsupported access. Assign cache isolation, cached/uncached instruction behavior and bus/DMA arbitration improvements to measured prerequisites before 1P; reset-vector entry alone is not disc boot |
| **1K: input/cards** | Digital input snapshot; bounded SIO0 transfer/ACK state and IRQ7; separate persistent card storage. Decide frontend persistence ownership and unload/write-failure policy before coding | Script buttons/disconnect/re-entry, serial bytes, checksums, failed writes and unload/reload persistence; independent frontend confirmation |
| **1L: disc boot** | Session-owned verified Disc/VFS reader; callback-thread/lock/close contract; CD FIFOs/timing/IRQ2/DMA3; actual sector/TOC data. Decide extension advertisement, eject/replace and minimum disk-control contract | Cross-sector/hunk bytes, IRQ/DMA ordering, reset retains grant, exactly-once closure; real firmware boot of redistributable disc, never EXE injection. If disk control is deferred to release, explicitly exclude multidisc qualification from 1P |
| **1M: SPU** | 24 voices, 512 KiB RAM, ADPCM/pitch/ADSR/mixing, DMA4/IRQ9; effects/CD mixing in separate increments; define short-batch audio policy | PCM/loop/envelope and IRQ traces, rational quotas in both audio callback modes, reset replay and active multi-voice allocation tests |
| **1N: MDEC/streaming** | Bounded quantization/IDCT and DMA0/1, real XA/CDDA; combined drive/SPU/MDEC/GPU/GTE workload | Synthetic macroblocks then redistributable stream, truncation/backpressure/reset; sustained CHD cache misses plus IRQ/DMA contention, starvation, AV drift, audio callback backpressure and peak memory without preloading |
| **1O: states** | Versioned bounded format with console/media/firmware identity, pending CPU/GTE/DMA/GPU/cache/timer/audio/drive work; include SIO transactions, ACKs and card writes; define whether/how card contents rewind | Round trips during active work and stale caches; malformed/wrong-version/wrong-media rejection is transactional, preserving RAM address and persistent saves; never restore host pointers or VFS handles |
| **1P: PS1 exit** | Legally supplied ROMs/games, correct 2 MiB map and timing in an existing achievements-capable frontend; resolve compatibility blockers from earlier slices | Exact software/content identities, scripted input and reference traces, native-cadence pacing and memory reports; achievement support stays off until qualified. No PS2 execution phase before this gate |

## After PS1: reference PS2 before optimization

The following are proposed Phase 2 subdivisions, not active work. Specify interfaces and memory budgets anew after 1P; the portable executor remains the ARM64 correctness oracle.

| Order | Reference scope | Exit evidence before dependent optimization |
|---|---|---|
| **2A: machine/EE** | Portable EE instruction/exception/MMU and memory/bus model, bounded scheduler, 32 MiB canonical guest RAM, user BIOS and ELF loading | Synthetic instruction/exception programs, reset aliases, boot validation/refusal, deterministic traces and memory map lifetime |
| **2B: IOP/SIF/devices** | Reuse R3000A where compatible; PS2-specific IOP memory, IRQs/timers/DMA, EE–IOP SIF communication; CDVD and SIO2/card contracts | Bidirectional IPC ordering, interrupts and transfer boundaries, IOP device programs, handle/persistence tests; do not treat PS1 device behavior as automatically PS2-correct |
| **2C: vector/graphics** | Software VU0/VU1, VIF, DMAC/GIF and reference GS with explicit synchronization | Differential vector/packet tests, reference frames and deterministic reset; bounded transfers and no hidden rendering-host ownership |
| **2D: audio/video decode** | Reference SPU2: two 24-voice cores, 48 total, 2 MiB shared sound RAM. Reference IPU before any accelerator | Known PCM/bitstream outputs, DMA/IRQ/backpressure and guest-clock AV traces; unsupported formats refused rather than fabricated |
| **2E: unified qualification** | BIOS/redistributable homebrew integration; console-specific state/version rules and Libretro AV/map lifecycle | PS1→PS2→PS1 load/reset/unload, correct 2/32 MiB maps and callbacks, state/media mismatch refusal and reference boot/frame traces in the same library |

### Phases 3–6 and physical-device return

- **3 — EE optimization:** fixed-width micro-ops, safe delay-slot/fusion transforms, masked RAM and event-bounded blocks behind `EeExecutor`. Only profiled EE handlers may use selective ARM64 naked assembly. Differential EPC/BD, IRQ/MMIO, self-modifying code and FP-edge tests come first. The <8 host cycles/instruction target belongs to an identified hot-block corpus, not whole-game speed. No JIT or executable-memory workaround.
- **4 — VU/GS offload:** reference-equivalent VIF/VU translation, swizzling and versioned shader cache; retain software fallbacks. Negotiate standard Vulkan capabilities and correct barriers, including Mali buffer-range policy. Measure cold/warm cache and actual tile residency separately; subpasses alone prove neither residency nor performance.
- **0D return — physical frontends/devices:** still deferred by explicit sequencing decision, required before mobile claims. Record named A12–A14 iPhone and mid-tier Adreno/Mali models, OS, frontend/core versions, supported rendering tiers, workload identifiers, capture duration, 60 Hz diagnostic presentation distribution, validation and peak process RSS. Agree measurable pacing thresholds before the run. Unsupported local read is a recorded limitation, not a positive test. No private Metal path is required.
- **5 — mobile tuning:** only reference-qualified IPU acceleration/HLE and deterministic idle skipping; thermal-duration runs on named devices and upper-mid-tier titles. Measure 30–60 FPS targets per title and <250 MB total process RSS on named 4–6 GB devices, separating core, driver and frontend where measurable. Do not label timing-changing profiles Hardcore-safe.
- **6 — release:** validated core options, disk control, portable states and compatibility profiles; ABI/dependency/licensing/notice audit and artifact checksums; long repeated-load and device stress sessions in independently maintained frontends. The project is licensed under Apache-2.0 (see `LICENSE`); vendored crates, the pinned Libretro headers and the GTE corpus keep their own licenses and notices, which the release audit must carry. Never ship firmware or commercial media. Publish supported formats/devices, known failures, state compatibility and reproducible evidence alongside binaries. Store submission and frontend features remain out of scope.

## Next session checklist

1. Read this receipt and reproduce the relevant baseline; preserve older probes and raw-data oracles.
2. Choose one bounded item: close a listed verification gap, or agree the 1I-a sprite design and capture oracle. Do not attempt the entire remaining emulator in one patch.
3. For production changes, run formatting, warning-denied debug/release Clippy, both workspace test variants, 1.88 tests and C probes, ARM64 checks, strict headless Vulkan and shader byte checks as applicable. Record skipped/unavailable checks explicitly.
4. Keep microbenchmarks, guest cycle models and physical presentation as three distinct measurements. Arrange operator-provided BIOS/media and devices only when their actual gates need them.