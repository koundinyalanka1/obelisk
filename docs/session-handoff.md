# Repository audit and delivery handoff · 7 December 2026

## Resume here

**Functional frontier: Phase 1H. Next work: mixed-mode media fixtures for the C probe, then the 1I-a rectangle/sprite slice.** One JIT-less Libretro library executes BIOS-independent PS1 homebrew with guest GTE projection/lighting and software textured polygons. It identifies PS1/PS2 discs, now including mixed-mode retail PS1 dumps, but refuses to boot them. PS2 execution, BIOS boot, controller/card protocols, real sound, save states and commercial-game qualification remain future work. Physical-device gate 0D remains deferred, not passed.

Read the [engineering contract](../AGENTS.md), its [delivery decisions](../AGENTS.md#delivery-decisions--7-december-2026), the [geometry checkpoint](ps1-geometry-checkpoint.md), and this handoff before implementing another slice. Agree on the exact Rust interfaces, bounded state, raw-output oracle and benchmark first. Neither session authorized a new phase or redefined a gate; the second recorded the owner's approval of the re-sequenced PS1 order.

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

### Maintenance completed in the first session

- [Diagnostic execution](../crates/obelisk-core-psx/src/diagnostic.rs) now checks its load epoch across frontend callback boundaries. Unload, deinit or environment replacement during poll/input/video/audio cancels the remaining frame, including the single-sample audio loop. No frontend callback is made while holding the runtime lock.
- A static atomic running guard rejects recursive diagnostic frames and survives reentrant deinit/reload. It adds no frame allocation and does not change the public ABI.
- [Environment replacement](../crates/obelisk-core-psx/src/lib.rs) invalidates software diagnostics as well as hardware/PS1 sessions; another successful load/format negotiation is required. A cold core stays cold.
- Three [lifecycle regression tests](../crates/obelisk-core-psx/src/tests/lifecycle.rs) cover cancellation at all five callback stages, nested runs and subsequent recovery, and accepting/rejecting/absent replacement environments. Tests that mutate the exported singleton are serialized. Before the fix, the cancellation test observed poll/input/video/audio after poll-triggered unload instead of poll alone.
- The [Vulkan C matrix](../tests/bench-suite/vulkan_probe.c) now requests ordinary destroy/recreate and sparse-mask-change checks for each forced positive tier, not just automatic selection. A forced-local/default-device refusal case also recreates; it expects zero images rather than a fabricated successful frame.
- Verification instructions now explicitly include the Rust 1.88 C release probes and release-profile Clippy for benchmark modules. Historical checkpoint counts were retained as historical, not silently relabeled as fresh passes.

These are bounded lifecycle/coverage repairs. No GPU opcode, guest device, BIOS, frontend, JIT, achievement client or PS2 executor was added.

## Second session · real media, RetroPal and firmware

The owner supplied two retail PS1 dumps, kept outside the repository, and chose RetroPal as the integration frontend. Neither dump identified at first. Both are mixed-mode discs: the ISO 9660 volume size covers the CD-DA tracks after the data track, and the reader compared it with the data track alone, returning `Truncated`.

- **Fix.** [`SectorReader::disc_span`](../crates/obelisk-media/src/lib.rs) reports frames from data LBA 0 to the end of the last track; it defaults to `sector_count`. For CUE sheets it includes later files (with their stored `INDEX 00` gaps), later tracks in a single-file BIN, and later tracks' `PREGAP` commands; a data-only sheet keeps the span equal to the data track. For CHDs it adds the data track's postgap and each later track's frames, unstored pregap and postgap; DVD CHDs span their units. [ISO identification](../crates/obelisk-media/src/iso.rs) accepts a volume up to that span, while every read stays inside the data track.
- **Tests.** Three new Rust tests, plus span assertions in existing track and CHD tests. They cover Redump-style multi-file, single-file and data-only layouts; CHD stored and unstored pregaps, postgaps, a leading audio track and DVD media; and ISO volumes that fit the span but put reads outside the data track, or exceed the span.
- **Not yet in the C probe.** The release-library media fixtures contain no mixed-mode disc ([debt item 7](#open-qualification-and-infrastructure-debt)).

| Dump | Container | SHA-1 | Identification (scratch native-file harness) |
|---|---|---|---|
| Tekken 3 (USA) | 3-track BIN/CUE | Track 1 `68f32a8657376cb4d4504c160fd5e8ae4a4f18d6`; cue `69d1f34ff24096b9fb95b45232ba684872cd8de2` | PS1. 268,934 data sectors: 135,072 Form 1, 133,862 Form 2 |
| Grand Theft Auto (USA) | 11-track BIN/CUE | Track 01 `e0b52f6b8db0b0200c8acab5f02ea1bc963d4d72`; cue `c757c7e8e1fcdf8edcbdb5ff84aeeb073f2f0601` | PS1. 26,404 data sectors: 23,516 Form 1, 2,888 Form 2 |
| Grand Theft Auto (USA) | CHD made locally from the BIN/CUE with chdman 0.289 | Local artifact | PS1, same sector counts, through the bounded hunk cache |
| Tekken 3 Track 1 alone | Single BIN | As above | Refused (`Truncated`) as designed: without its sheet the volume cannot be bounded |

The harness was a scratch program linking `obelisk-media` with a native-file `Source`. It is not a frontend session or part of the repository, and it did not load the release library. The Form 2 sectors are stream data that the current reader refuses; booting these discs needs 1L-b raw/Form 2 access, then 1M-b/1N for XA audio and movies.

**RetroPal.** Its C Libretro layer handles the system and save directories, `SET_VARIABLES` (which this core uses for options), memory maps and an rcheevos client. It explicitly returns false for `GET_VFS_INTERFACE`, so this core can load nothing in RetroPal today. RetroPal currently ships other PS1 and PS2 cores; replacing them is the goal of the [integration plan](#retropal-integration), not a claim of this session.

**Running PS1 without a retail BIOS.** The owner asked whether this is possible. For PS1 it is: OpenBIOS from the PCSX-Redux project is a from-scratch BIOS replacement whose source repository is MIT-licensed, with `third_party` code under its own licenses. A complete BIOS image loads through the same 1J firmware path as a retail BIOS, so the core needs no high-level BIOS emulation. RetroPal already bundles an OpenBIOS image in its system files for its current PS1 core, so this core would only accept it from the frontend's system directory, identified by hash; the core itself still ships no firmware. Accepting it needs the owner's decision and compatibility measured against a retail BIOS. RetroPal labels that image GPL-2.0 in its catalog while its own notices file carries the MIT text; that inconsistency is RetroPal's to resolve. A retail BIOS stays the development and qualification reference. PS2 has no comparable replacement and needs a user-supplied BIOS.

This session added no emulation slice, BIOS, frontend code or RetroPal change.

## Verification receipt

### macOS arm64 · 7 December 2026 (mixed-mode media fix)

After the media change, `scripts/build.sh check msrv` passed on the same host: macOS 27.2.1, Apple M4 Pro, stable Rust/Cargo 1.100.1 and staged 1.88.0.

| Check | Result |
|---|---|
| Formatting and Clippy | Passed: warning-denied workspace/all-targets/all-features and release-profile PS1 checks |
| Stable workspace tests | **270 default / 279 all-feature passed**, three more than the run below; four debug-visible benchmark tests ignored in each run |
| Rust 1.88 | **279 all-feature tests passed**; ARM64 Android and iOS checks passed (compile only) |
| C release probes | Default and diagnostic libraries passed on stable and 1.88 with the existing fixtures, which contain no mixed-mode disc |
| Ordinary release artifact | Built |

Not rerun for this change: `bench`, `package`, `cross`, iOS Simulator, Android emulator and the Linux-only Vulkan stage.

### macOS arm64 · 7 December 2026 (first run on this host)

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
7. **Mixed-mode media fixtures:** the disc-span fix is covered by Rust unit tests and the local retail-dump run above, not by the release-library probe. Extend `media_fixtures.py`, `verify_media` and the C probe with synthetic Redump-style discs: multi-file and single-file CUEs with CD-DA tracks, a CHD with stored and unstored pregaps, and an orphaned audio-only sheet that must be refused.
8. **RetroPal content access:** the core loads nothing in RetroPal until [R0](#retropal-integration) is resolved.

## Remaining PS1 delivery contracts

The [engineering table](../AGENTS.md#remaining-ps1-work-in-proposed-delivery-order) is the delivery order the owner approved on 7 December 2026: 1I → 1J → 1M-a → 1L-a → 1K → 1L-b → 1M-b → 1N → 1O, then the 1P exit, with the conditional 1Q before it. The BIOS programs the SPU and checks the drive before its shell reads the controller, so register-level sound and an empty-tray drive come before input. Close these decisions before each slice:

| Slice | Bounded work and interface decisions | Required acceptance / stop condition |
|---|---|---|
| **1I-a: rectangles/sprites** | GP0 `60h..7Fh`; fixed packet state for opcode/color, XY, optional UV/CLUT and optional size; reuse established sampler/composition only where rectangle semantics agree. Proposal: heap-free `Packet::Rectangle(RectanglePacket { op, received, color, xy, uv_clut })` in a new `gpu/rectangle.rs`; keep E1 flip bits 12–13, which are masked off today. Settle from captures before coding: whether rectangles dither, texture coordinates after left/top clipping, flips with odd widths, and coordinate wraparound | Variable/1×1/8×8/16×16 raw GPUREAD oracles, clipping/offset/UV wrap, odd sizes, flips, transparent/STP/mask cases, parser reset at every prefix and packets split across DMA nodes; agree capture provenance (published SCPH-5501 results and/or the MIT-licensed `ps1-tests` expectations) and submission-only benchmark before coding. Release probe `phase1i-sprites.exe`; `desktop_sprite_microbenchmark` times 16×16 palette and 64×64 direct-color sprites, warm and after cache clear |
| **1I-b: other GPU commands** | Lines/polylines and terminators; overlap-aware VRAM copy; GPUREAD info; GPU IRQ1. Drawing runs alongside the CPU and stalls it only on a full command FIFO, replacing today's per-pixel CPU charge | Raw capture comparisons, malformed/incomplete packet behavior, command reset, DMA readiness and IRQ acknowledgement; CPU/DMA stall traces with full and idle FIFOs; qualify FIFO/self-texturing separately |
| **1I-c: display/timing** | Resolution/ranges, PAL/interlace, 24-bit scanout, draw-to-display and texture-disable semantics; bounded maximum buffers; raster/timers/audio and standard AV notifications change together | Mid-session mode switches, byte/pitch correctness, field parity, blanking/IRQ traces, audio totals and reset; explicitly defer unsupported modes rather than accepting them as implemented |
| **1J: firmware/CPU/bus** | User BIOS through system directory/VFS, read-only 512 KiB ROM and reset vector; direct EXE stays BIOS-free. Identify model/region by hash; define BIOS selection/region mismatch, firmware-only load versus diagnostic no-game, cache/memory-control behavior. Start with BEV set; implement cache isolation; give each boot mode its own exception and A0/B0/C0 policy; execute a GTE command at EPC before taking an interrupt, because the BIOS handler skips it. Accepting the OpenBIOS image RetroPal bundles waits for the owner's decision | Synthetic ROM reset/exception tests, an interrupt landing on a GTE command, missing/truncated/unknown firmware refusal, real BIOS first unsupported access. Assign cache isolation, cached/uncached instruction behavior and bus/DMA arbitration improvements to measured prerequisites before 1P; reset-vector entry alone is not disc boot |
| **1M-a: SPU registers** | Control/status/voice registers, 512 KiB sound RAM, transfer FIFO, DMA4/IRQ9 with silent output; the BIOS programs these before its intro and shell | DMA/IRQ and sound-RAM transfer traces; real BIOS passes its SPU setup. Silence is not sound emulation |
| **1L-a: empty-tray drive** | Indexed CD registers, command/response FIFOs, IRQ2, no-disc and lid states; no disc data yet | Command/response bytes and IRQ order per state and across reset; real BIOS passes its drive checks and reaches its shell with no disc |
| **1K: input/cards** | Digital, then analog, input snapshot; bounded SIO0 transfer/ACK state and IRQ7; card 1 as a separate bounded 128 KiB `RETRO_MEMORY_SAVE_RAM` image persisted by the frontend (decided); the core writes no card files. Decide second-card and unload policy before coding | Script buttons/disconnect/re-entry, serial bytes, checksums, failed writes and unload/reload persistence; BIOS shell navigated by scripted input; confirmation in RetroPal once R0 is resolved |
| **1L-b: disc boot** | Session-owned verified Disc/VFS reader; callback-thread/lock/close contract; data FIFO, seek/read timing and DMA3; Form 2, raw 2352-byte sector and TOC access (real data tracks interleave Form 2 stream sectors; the reader returns only Form 1 today). Decide extension advertisement, eject/replace and minimum disk-control contract | Cross-sector/hunk bytes, IRQ/DMA ordering, reset retains grant, exactly-once closure; real firmware boot of redistributable disc, never EXE injection; then the operator's retail dumps reach their title screens. If disk control is deferred to release, explicitly exclude multidisc qualification from 1P |
| **1M-b: sound** | Builds on 1M-a: 24 voices, ADPCM/pitch/ADSR/mixing; effects/CD mixing in separate increments; define short-batch audio policy | PCM/loop/envelope and IRQ traces, rational quotas in both audio callback modes, reset replay and active multi-voice allocation tests |
| **1N: MDEC/streaming** | Bounded quantization/IDCT and DMA0/1, real XA/CDDA; combined drive/SPU/MDEC/GPU/GTE workload | Synthetic macroblocks then redistributable stream, truncation/backpressure/reset; sustained CHD cache misses plus IRQ/DMA contention, starvation, AV drift, audio callback backpressure and peak memory without preloading |
| **1O: states** | Versioned bounded format with console/media/firmware identity, pending CPU/GTE/DMA/GPU/cache/timer/audio/drive work; include SIO transactions, ACKs and card writes; define whether/how card contents rewind | Round trips during active work and stale caches; malformed/wrong-version/wrong-media rejection is transactional, preserving RAM address and persistent saves; never restore host pointers or VFS handles |
| **1Q: interpreter speed (conditional)** | Runs if a full guest workload drops below about 3× real time on the desktop host (A12–A14 phones are roughly 2–3× slower per core). Faster interpreter, e.g. predecoded instructions and cheaper device-event checks, behind the reference interpreter. No JIT, executable or writable-and-executable memory, or downloaded code; guest-visible memory, maps and timing unchanged for achievements | Identical RAM, IRQ, video and audio traces against the reference over all release probes and recorded game sessions; host time per guest instruction before and after |
| **1P: PS1 exit** | Legally supplied ROMs/games, correct 2 MiB map and timing in RetroPal's achievements client; resolve compatibility blockers from earlier slices | Exact software/content identities, scripted input and reference traces, native-cadence pacing and memory reports; achievement support stays off until qualified. No PS2 execution phase before this gate |

## RetroPal integration

RetroPal is the owner's chosen integration frontend. Its own repository owns every RetroPal change; this repository supplies the core, its build entry and evidence. The stages follow the pattern RetroPal already uses for another Rust core.

| Stage | Work | Evidence |
|---|---|---|
| **R0: content access (open decision)** | RetroPal refuses `GET_VFS_INTERFACE`, and this core never opens native paths. Recommended: RetroPal adds read-only VFS v1 backed by its existing file access. The alternative is amending this contract to allow a native-path fallback when no VFS is offered | RetroPal loads the 1A–1H homebrew and the C-probe media fixtures through the core; refusal paths still close every handle |
| **R1: artifacts** | A `Makefile.libretro` that accepts RetroPal's build variables (`CC`, `platform`, `LDFLAGS`, `SHARED`, `TARGET`, `GIT_VERSION`) and builds with Cargo: `libobelisk_psx_libretro_android.so` per Android ABI and an iOS framework | RetroPal's verifier: 16 KiB `PT_LOAD` alignment, GNU build ID, no writable-and-executable segment, only `retro_*` exports and expected NEEDED libraries on Android; arm64 Mach-O, minimum iOS 15, install name and provenance section on iOS. `scripts/package.sh` already enforces exports, alignment and install names |
| **R2: contract** | Option keys through `SET_VARIABLES`; memory maps and `RETRO_MEMORY_SYSTEM_RAM`; card 1 as `SAVE_RAM` from 1K; achievement support stays off until qualified | RetroPal host tests against a pinned core revision; homebrew sessions on the Android emulator and iOS Simulator (not 0D evidence) |
| **R3: PS1 replacement** | After 1P, RetroPal can switch its PS1 catalog to this core, keeping its current core as a fallback until device qualification | 0D on named physical devices: sustained full speed, audio continuity, thermals and peak RSS. PS2 replacement waits for Phases 2–5 |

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

1. Read this receipt and reproduce the baseline with `scripts/build.sh check msrv`; preserve older probes and raw-data oracles.
2. Close [debt item 7](#open-qualification-and-infrastructure-debt): mixed-mode media fixtures in the C probe.
3. Ask the owner for the two open decisions: RetroPal content access ([R0](#retropal-integration)) and whether this core should accept OpenBIOS as firmware.
4. Agree on the 1I-a interface, capture provenance and benchmark from the table above, then implement it; continue with 1I-b and 1I-c.
5. When 1J needs it, ask the owner for an SCPH-5501 BIOS (MD5 `490f666e1afb15b7362b406ed1cea246`), and later SCPH-5500 and SCPH-5502 for region handling. Record hashes, never files.
6. Once games reach their title screens (1L-b), measure the full-workload desktop headroom that decides whether 1Q runs.
7. For production changes, run formatting, warning-denied debug/release Clippy, both workspace test variants, 1.88 tests and C probes, ARM64 checks, strict headless Vulkan and shader byte checks as applicable. Record skipped/unavailable checks explicitly. Keep microbenchmarks, guest cycle models and physical presentation as three distinct measurements.
