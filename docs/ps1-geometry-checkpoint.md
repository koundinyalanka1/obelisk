# PS1 geometry checkpoint and release path

This is the historical geometry checkpoint. The [subsequent repository handoff](session-handoff.md) records the 7 December maintenance changes, fresh verification, coverage debt, and expanded delivery contracts. Counts and timings below remain the original reported evidence, not results inferred from today's source inventory.

Obelisk is one Libretro core. The milestone here is **BIOS-independent PS1 homebrew transforming a mesh and rendering a lit, textured image**, not commercial game boot. No frontend or new C ABI was added. The production PS1 path uses the software GPU. The Vulkan path in the diagnostic build exercises a separate 4×4 image; it does not accelerate the guest.

## What changed in this stretch

- **1F — indexed textures.** The GPU resolves 4-bit nibbles and 8-bit bytes in packed VRAM, then looks the index up in a CLUT. Index zero can draw a color; a looked-up zero is transparent. The bounded texel and palette caches have distinct invalidation rules. The release guest changed both palettes and texture depths, with guarded RGB555 results and reset replay.
- **1G — polygon composition.** Flat and Gouraud modulation, destination-coordinate dithering, four blending modes and mask protection share a pixel writer. Source STP decides whether a textured pixel blends; the destination mask cannot turn blending on. Both release builds drew intersecting quads in opposite orders. All 524,288 VRAM pixels, including bit 15, matched the C oracle. The overlapping pairs changed from `c2b5c610` to `1509b14a` when draw order changed.
- **1H — guest geometry.** The shared R3000A can issue COP2 transfers and commands without owning any PS1 state. The PS1 machine owns its data/control registers, FIFOs, fixed-point accumulators and projection divider. The CPU still supports callers with no COP2. Unknown commands aren't silently turned into no-ops. The guest uses actual projection, facing, ordering depth, and lighting results, not a precomputed GPU packet.

## Trace one frame end to end

1. The frontend calls `retro_load_game`. The [session loader](../crates/obelisk-core-psx/src/playstation.rs) obtains content through frontend VFS and validates its bytes. A bounded standalone `PS-X EXE` can boot directly. A verified PS1 or PS2 disc is identified and **refused**; the reader is closed. No BIOS is bundled.
2. The [PS1 machine](../crates/ps1-core/src/lib.rs) restores the direct-entry image and creates the CPU and devices. The Libretro session publishes the machine's 2 MiB RAM allocation. `retro_run` polls input; guest controller state and memory cards are not implemented. Reset uses the saved image, does not reopen VFS, and leaves the RAM address unchanged.
3. During a field the CPU, DMA, raster, timers and IRQ controller share the guest clock. [CPU COP2 dispatch](../crates/cpu-r3000a/src/cop2.rs) checks CU2 and uses the existing GPR load and exception machinery. The [PS1 GTE](../crates/ps1-core/src/gte.rs) provides register side effects and integer arithmetic. RTPT sends three projected coordinates and depths to FIFOs; NCLIP computes winding, AVSZ3 ordering depth, and NCCS an RGB value with a GPU command in its high byte.
4. The guest decides what to draw. It culls a face in guest code, inserts two packets into a DMA6-cleared ordering table, and starts DMA2. The [software GPU](../crates/ps1-core/src/gpu.rs) sees the same GP0 stream as it would from CPU stores. It rasterizes into 1 MiB of RGB555/STP VRAM and converts the visible 256×240 window to XRGB8888. GPUREAD retains the high bit; the video callback alone cannot validate it.
5. The frontend receives video and the rational 44.1 kHz audio quota. Audio is still silence. Unload withdraws the RAM mapping; save states and advertised achievement support remain off.

## The release acceptance scene

The [guest assembler](../tests/bench-suite/ps1_projection_fixture.py) supplies model-space positions, normals, light parameters, UVs and texture data. It does **not** supply projected coordinates, ordering buckets or list links. Its camera transform is `(Y+16, -Z-32, 768-X)`, with focal distance 64. Three different input faces yield windings **+256, −64, +256** and ordering buckets **3, 6, 7**. The guest discards the negative-winding face. DMA traverses **far, then near** despite their input order.

The [independent C frontend test](../tests/bench-suite/ps1_projection_probe.h) checks the camera results, flags, depth and color FIFOs, packet words, guarded ordering table and DMA end state. It checks every visible pixel and all **672 packed RGB555 words** in a guarded 48×28 readback. The pair `80001866` distinguishes a transparent near texel showing the far face from its neighbor drawing black with STP. Both Rust 1.88 release variants reached `3148c0de`. Across reset, the full 2 MiB RAM state, field checkpoints, video and **5,897 silent stereo frames over eight fields** repeated without a moved RAM map.

## Evidence and limits · 7 December 2026

- **Arithmetic, independently of timing:** all 73,600 register readbacks in the [1,150-vector upstream corpus](../tests/bench-suite/fixtures/gte/README.md) matched, including every documented command. The source hash, conversion procedure and license travel with the fixture; it is not embedded in production. Separately, two [published console divider sweeps](https://psx.wiki/tests/raw/20260927T0000Z-5501a-card-g3/gteres/03GDV.txt) matched 514 RTPS results and flags. These are comparisons to existing captures, not a new console run.
- **Functional hazards:** the [port tests](../crates/ps1-core/src/gte/port/tests.rs) reproduce the six [cached register-write tests](https://psx.wiki/tests/gte-store-delay/) at all five instruction spacings. In particular, writing IR1=3 over 2 then squaring it can give **3, 4 or 9**, depending on spacing. Other cases check busy waits, IRQs, and an in-flight store across a field boundary. Timing is in guest ticks: uncached execution, RAM-access latency, unmeasured operand phases and intermediate result collisions are not cycle-qualified.
- **Portable regressions:** on x86_64 Linux, 262 default and 268 all-feature tests passed with stable Rust 1.99.1; the 268 all-feature tests also passed with Rust 1.88.0. Formatting, warning-denied workspace Clippy and the ordinary release build passed. Both release-library probes retained ABI/layout, media/refusal, IRQ, DMA and previous GPU checks. ARM64 iOS and Android type-checked on 1.88. The strict headless Vulkan gate matched the software image on all three paths with zero validation errors; the five embedded shader modules matched regenerated bytes.
- **Allocation and time:** the normal and diagnostic configurations each counted zero calling-thread Rust allocations in four warmed fields with changing projected vertices, active DMA, interrupts, composed textures and scanout. Six release benchmark workloads passed separately. The fixed three-vertex RTPT corpus measures arithmetic only: 50–175 ns/command in three serial x86_64 Linux host runs, 41 ns in the later full benchmark run. Those host measurements do not measure emulator timing, total process RSS, game cadence or physical presentation.

To reproduce the two most useful checks from a macOS or Linux shell at the workspace root:

```sh
cargo test --locked --offline -p ps1-core --lib gte::
RUSTUP_TOOLCHAIN=1.88.0 python3 tests/bench-suite/check_core.py
```

The first checks settled arithmetic and CPU/device interactions. The second loads both actual release libraries and runs the guest through frontend callbacks. Neither needs a BIOS or disc.

When using the staged toolchain, first export `RUSTUP_HOME="$PWD/.tools/rustup-msrv"` in the shell (see [building](building.md#rust-188-toolchain)), or run `scripts/build.sh msrv`. Setting `RUSTUP_TOOLCHAIN` alone does not install or locate that isolated toolchain.

## Where to restart

The slice summaries below predate the 7 December 2026 re-sequencing. The [approved delivery order](../AGENTS.md#remaining-ps1-work-in-proposed-delivery-order) puts register-level SPU (1M-a) and an empty-tray drive (1L-a) before input (1K), then disc boot (1L-b), sound (1M-b), 1N and 1O, with a conditional speed slice (1Q) before the 1P exit.

**1I — GPU commands before display changes.** Start with GP0 rectangle/sprite packets (`60h..7Fh`) in the existing decoder: hold only opcode/color, XY, optional UV/CLUT, and optional variable size. Reuse sampler, draw bounds, offsets and mask/blend rules, but verify rectangle-specific dithering and flip behavior; do not assume triangle rules apply. Test variable, 1×1, 8×8 and 16×16 forms via GPUREAD, including clipped origins, odd widths, flips and masked/transparent destinations. Compare raw words to console captures and measure fixed-size sprite submission separately from scanout. Then add lines and polyline terminators, VRAM copy with overlapping source/destination, GPUREAD info and GPU IRQ1. Separately change scanout geometry, clocks, blanking, audio quotas and Libretro AV notifications together for resolution/range changes, PAL and interlace. No part of 1I is counted as done here.

**1J–1L — turn recognition into disc boot.** Add a firmware reset path through the frontend system directory/VFS, retaining direct EXE boot. Start with a synthetic 512 KiB ROM and exception-vector tests, then use an operator-supplied retail BIOS. Add digital pad/SIO0 and a distinct persistent memory-card image; check bytes, checksums and persistence. Let a loaded session own its verified disc reader, implement CD registers/FIFOs/IRQ2/DMA3, and test seek/read/reset/handle closure across tracks and CHD hunk boundaries. The milestone is firmware boot of a redistributable disc, not injecting its executable into RAM.

**1M–1P — finish PS1.** Replace silence with the 24-voice SPU and DMA4/IRQ9, verify PCM and loop/envelope behavior; then implement MDEC, XA and CDDA and measure AV drift. A versioned save state must preserve partially completed GPU, GTE, DMA, audio and media operations, valid stale caches and timing debt, without restoring host pointers. Reject invalid states without changing the session. Run CPU/GTE ROMs and representative operator-supplied games at native cadence; qualify RAM maps and timing in an independently maintained achievements-capable frontend before enabling the achievement flag.

**0D — deferred, not passed.** Desktop software Vulkan validation and ARM64 type checks are useful but cannot measure physical presentation, device memory or thermals. On the specified A12–A14 iPhone and Adreno/Mali devices, record frontend/core versions, rendering tier, workload, actual frame pacing, validation and peak process RSS. Keep this evidence separate from emulator tick costs and host microbenchmarks.

**2–6 — beyond PS1.** After the PS1 exit, implement reference PS2 EE/VU/IOP, DMA, GIF/GS, BIOS/ELF boot and the 32 MiB guest RAM map in the same library. Establish repeatable reference traces before Phase 3 EE specialization or Phase 4 VU/GS offload. Phase 5 is measured title/device tuning, including thermal and memory limits. Phase 6 is compatibility, state/ABI/licensing audits, disc control, and independent frontend release testing. PS2 is still identification-only. No frontend or achievement service belongs in these phases.

The [engineering roadmap](../AGENTS.md#roadmap-and-exit-gates) contains the detailed exit criteria, [portable verification commands](../AGENTS.md#running-portable-verification) and [strict headless Vulkan procedure](../AGENTS.md#vulkan-diagnostic-gate).
