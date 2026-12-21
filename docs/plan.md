# PlayStation 2 Optimization Plan: Sustained 60 FPS Across Devices

> **Proposal.** Read the [implementation review and test results](results.md)
> for the actual execution paths, correctness constraints and measured costs.
> The projected multipliers below are hypotheses. When a replay exposes a
> regression, reproduce it, correct the affected path and retest all eight.

## 1. Overall Architecture & End-to-End Assessment

Obelisk's PlayStation 2 implementation shares a single unified Libretro core (`obelisk_psx_libretro`), VFS/media layer, dual-console SPU/R3000A IOP foundation, and `gpu-hal` Vulkan v5 / RetroPal Metal V1–V2 presentation pipeline with PlayStation 1. All eight retail qualification titles currently boot through full BIOS/CDVD authentication into interactive gameplay with verified video, DualShock input, memory cards, and 48 kHz SPU2 stereo + reverb audio.

The core hardware-oriented architecture is sound and does **not** require a JIT, runtime code generation, per-device workarounds, or per-title hacks. Reaching sustained native field cadence (`59.94 fields/s` NTSC / `50.00 fields/s` PAL) across general hardware—including mid-tier mobile phones under a 2.5–3.5 W thermal envelope—requires eliminating five structural bottlenecks that currently dominate active-frame host cost:

1. **Near-zero 3D GS GPU compute coverage** (forcing almost all retail 3D draws onto scalar CPU software rasterization and dirty-page uploads).
2. **`2-tick` board scheduler grant fragmentation** (`600k–2M` scheduler turns per field and `1.4 KiB` `Cpu` clones in `WaitLoop`).
3. **Uncached R5900 instruction decode and per-access address translation** (`Option<u128>` widening on every scalar load/store and software Newton-Raphson `sqrt`).
4. **Scalar `f64` 4-lane VU execution, uncached `VU0` microcode, and word-by-word `VIF` unpacking**.
5. **Sample-by-sample `SPU2` mixing and scalar $O(N^3)$ `IPU` MPEG-2 IDCT / color conversion**.

### 1.1 Current PS2 System Architecture

```mermaid
flowchart TD
    Frontend["Libretro Frontend (Presentation, Audio, Input, VFS)"]
    ABI["Libretro ABI + Vulkan v5 / Metal V1-V2 / Software"]
    Session["obelisk-core-psx Session & Content Detection"]
    Sched["PS2 Board Scheduler (294.912 MHz EE / 36.864 MHz IOP)"]

    EE["EE R5900 + COP0 TLB + COP1 FPU + 128-bit MMI"]
    VU["VU0 (Macro/Micro) & VU1 (Micro + XGKICK)"]
    DMAC["10-Channel DMAC + MFIFO + 16 KiB Scratchpad"]
    VIF["VIF0 / VIF1 Unpackers"]
    GIF["GIF Arbiter (PATH1 / PATH2 / PATH3)"]
    IPU["IPU MPEG-2 Macroblock Decoder"]
    IOP["IOP R3000A + SIF0/SIF1 + Timers + CDVD"]
    SPU2["Dual-Core SPU2 (48 Voices + Stereo Reverb @ 48 kHz)"]

    GSBatch["GS Deferred Batch (1024-cap, Flat Non-Z Only)"]
    GSSoft["CPU Software Rasterizer & obelisk-gs Worker (Current 3D Path)"]
    DirtyVRAM["4 MiB CPU VRAM Mirror + 512 x 8 KiB Dirty-Page Uploads"]
    GPUHAL["gpu-hal Compute Bin/Draw + Scanout (Vulkan / Metal)"]

    Frontend --> ABI --> Session --> Sched
    Sched --> EE
    Sched --> VU
    Sched --> DMAC
    Sched --> IOP
    DMAC --> VIF --> VU
    DMAC --> GIF
    DMAC --> IPU
    VIF --> GIF
    VU --> GIF
    IOP --> SPU2
    GIF --> GSBatch
    GSBatch -- "Rejected (>95% of 3D draws) or checkpoint()" --> GSSoft
    GSSoft --> DirtyVRAM --> GPUHAL
    GSBatch -- "Flat non-Z / PSMCT32 sprite copy" --> GPUHAL
    GPUHAL --> Frontend
```

### 1.2 Component-by-Component Assessment

| Component | Key Source Files | Current Implementation | Optimization Assessment |
| :--- | :--- | :--- | :--- |
| **GS Compute & Rasterizer** | [`batch.rs`](../crates/gpu-hal/src/gs/batch.rs), [`draw.rs`](../crates/gpu-hal/src/gs/draw.rs), [`ps2_gs_draw.comp`](../crates/gpu-hal/shaders/ps2_gs_draw.comp) | `defer()` handles only flat, non-Z, non-fog `PSMCT32`/`24` draws and `PSMCT32` sprite blits; all Z-buffered, `STQ`, Gouraud, CLUT (`PSMT4`/`8`), and `PSMCT16` draws run on CPU via `checkpoint()` | **Critical (#1)** — CPU software triangle rasterization + dirty-page uploads consume 40–75% of active 3D fields |
| **GPU Submission** | [`ps1.rs`](../crates/gpu-hal/src/vulkan/ps1.rs), [`metal.rs`](../crates/gpu-hal/src/metal.rs) | Single `1024`-command batch staged at VBlank after stalling on `finish_scanout`; GS compute dispatched only inside `frame()` | **Critical** — zero mid-field CPU/GPU overlap; full 8 KiB page re-uploads every field |
| **Board Scheduler** | [`scheduler.rs`](../crates/obelisk-core-psx/src/ps2/scheduler.rs), [`wait.rs`](../crates/cpu-r5900/src/wait.rs) | Falls back to `2`-tick EE grants on most DMA combinations; caps `only_vif1`/`path3` to `8` ticks and active VU windows to `16–32` ticks; `WaitLoop` clones `1.4 KiB` `Cpu` | **Critical (#2)** — `600k–2M` scheduler turns/field hurt host cache locality and block idle-loop skipping |
| **DMAC, VIF & GIF** | [`dmac.rs`](../crates/obelisk-core-psx/src/ps2/dmac.rs), [`vif.rs`](../crates/obelisk-core-psx/src/ps2/vif.rs), [`gif.rs`](../crates/obelisk-core-psx/src/ps2/gif.rs) | Exact tag/arbitration semantics; `VIF` unpacks one 32-bit word and one scalar lane (`c % D`) at a time; `GIF` disables streaming on `IMAGE` mode | **Very high potential** — contiguous multi-QW DMA bursts and SIMD `VIF` `UNPACK` cut stream cost by 5×–10× |
| **EE R5900 Core** | [`lib.rs`](../crates/cpu-r5900/src/lib.rs), [`execute.rs`](../crates/cpu-r5900/src/execute.rs), [`float.rs`](../crates/cpu-r5900/src/float.rs), [`mmi.rs`](../crates/cpu-r5900/src/mmi.rs) | Raw 32-bit fetch + nested `match` decode every cycle; `Option<u128>` bus loads; software 6-div Newton-Raphson `sqrt`; scalar `MMI` | **Very high potential** — pre-decoded I-cache, direct data-TLB pointers, hardware `fsqrt`, and SIMD `MMI` yield ~2×–2.5× speedup |
| **VU1 & VU0** | [`vu.rs`](../crates/cpu-r5900/src/vu.rs) | `VU1` uses `AccessCache` but converts all 4 lanes via scalar `f64` and shifts pipeline arrays every cycle; `VU0` lacks `AccessCache` (`step_scalar()`) | **Very high potential** — `VU0` `AccessCache`, dead-flag elision, and bit-exact guarded NEON `float32x4_t` yield 3×–5× speedup |
| **IOP & SPU2** | [`iop_bus.rs`](../crates/obelisk-core-psx/src/ps2/iop_bus.rs), [`spu2.rs`](../crates/audio-spu/src/spu2.rs) | Shared `cpu-r3000a` IOP; `SPU2` mixes 48 voices + 2 reverbs sample-by-sample every `768` IOP ticks with unconditional `NAX`/IRQ checks | **High potential** — 16–64 sample block mixing, SIMD FIR/reverb, and wider IOP deferral horizons |
| **IPU Video** | [`ipu.rs`](../crates/obelisk-core-psx/src/ps2/ipu.rs) | Exact bit-streaming VLC state machine, but $O(N^3)$ 512-multiply scalar `idct()` and per-pixel scalar YCbCr→RGBA `colour()` | **High potential in FMV games** (*Robot Wars*, *FMA3*) — DC shortcut + butterfly SIMD IDCT & CSC yield 6×–10× speedup |
| **Media & Save States** | `obelisk-media`, [`mod.rs`](../crates/obelisk-core-psx/src/ps2/mod.rs) | Bounded VFS reads, 2-hunk CHD cache, deterministic `State` serialization (`PS2S` v6) | **Preserve invariants** — add sequential sector prefetch for streaming titles without altering state format |

---

### 1.3 Baseline Measurements & Target Field Budget

Release measurements across the 8 archived gameplay scenes establish the baseline before optimization:

| Workload | Region / Cadence | M4 Pro Rate | M4 Pro Median | M4 Pro P95 | Unique Pictures | Android ARM64 Emu Rate |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| *Dragon Ball Z: Budokai Tenkaichi 3* | NTSC (`59.94 Hz`) | `20.98 fields/s` | `5.27 ms` | `122.49 ms` | `265 / 600` | `15.72 fields/s` |
| *Naruto Shippuden: Ultimate Ninja 5* | PAL (`50.00 Hz`) | `22.80 fields/s` | `13.28 ms` | `93.68 ms` | `273 / 500` | `15.32 fields/s` |
| *Robot Wars: Arenas of Destruction* | PAL (`50.00 Hz`) | `11.08 fields/s` | `91.85 ms` | `96.72 ms` | `500 / 500` | `7.10 fields/s` |
| *Grand Theft Auto: Vice City* | PAL (`50.00 Hz`) | `15.90 fields/s` | `66.16 ms` | `84.41 ms` | `499 / 500` | `9.89 fields/s` |
| *Grand Theft Auto: San Andreas* | PAL (`50.00 Hz`) | `19.96 fields/s` | `48.20 ms` | `103.21 ms` | `251 / 500` | `12.82 fields/s` |
| *The Simpsons: Hit & Run* | NTSC (`59.94 Hz`) | `9.42 fields/s` | `108.16 ms` | `120.06 ms` | `536 / 600` | `6.29 fields/s` |
| *Tenchu: Wrath of Heaven* | PAL (`50.00 Hz`) | `25.53 fields/s` | `38.67 ms` | `43.35 ms` | `500 / 500` | `22.91 fields/s` |
| *Fullmetal Alchemist 3* | NTSC (`59.94 Hz`) | `21.93 fields/s` | `50.94 ms` | `78.74 ms` | `301 / 600` | `14.12 fields/s` |

#### Bimodal Field Cost & Mid-Tier Mobile Scaling

Half-rate (`30 fps` / `25 fps`) titles such as *Dragon Ball Z* (`265 / 600` unique pictures) alternate between an **idle VBlank-wait field** (`5.27 ms` on M4 Pro) and an **active 3D render field** (`85–122.49 ms` on M4 Pro). Full-rate (`60/50 fps`) and FMV titles such as *The Simpsons: Hit & Run* (`108.16 ms` median, `120.06 ms` P95) and *Robot Wars* (`91.85 ms` median) pay the active-render cost on **every field**.

Under a sustained 2.5–3.5 W mobile SoC thermal envelope, a mid-tier ARM64 big core sustains ~`0.35×–0.42×` the single-thread scalar throughput of an M4 Pro performance core:
- Current `85–122 ms` M4 Pro active fields correspond to **`~210–320 ms` on a mid-tier phone** → requires a **14×–20× active-field host CPU reduction** (`< 5.5 ms` P95 on desktop/M4 Pro, `≤ 16.0 ms` P95 on mid-tier phones).
- Current `5.27 ms` M4 Pro idle fields correspond to **`~13–15 ms` on a mid-tier phone** → requires a **3× idle-field reduction** (`< 4.5 ms` on mid-tier phones) to preserve thermal headroom.

#### Target Per-Field Host Budget on Mid-Tier Mobile (`16.68 ms` NTSC Field)

| Subsystem | Projected Unoptimized Mid-Tier Cost | Post-Plan Target (Mean / Heavy P95) | Primary Mechanism |
| :--- | :--- | :--- | :--- |
| **GS Rasterization & VRAM Sync** | `110–170 ms` (CPU software + page copies) | `0.8 ms / 1.6 ms` host (`3–5 ms` async GPU) | Full 3D/CLUT/Z GPU-resident Vulkan & Metal compute; retire CPU `checkpoint()` |
| **Scheduler, DMAC, VIF & GIF** | `45–70 ms` (`600k–2M` `2–8` tick turns) | `1.8 ms / 2.8 ms` | Multi-QW DMA slice batching (`32–512` ticks), zero-clone PC-cached `WaitLoop`, SIMD `VIF` |
| **EE R5900 + COP1 + MMI** | `35–55 ms` (raw decode + TLB + `Option<u128>`) | `4.2 ms / 5.8 ms` | Pre-decoded `DecodedOp` page cache, register burst state, direct TLB host pointers, SIMD `MMI` |
| **VU1 + VU0 Geometry/Physics** | `25–45 ms` (scalar `f64` + `VU0` `step_scalar`) | `2.0 ms / 3.2 ms` | `VU0` `AccessCache`, dead-flag elision, bit-exact guarded NEON `float32x4_t` |
| **IOP + SPU2 + IPU + Media** | `10–30 ms` (per-sample SPU2 + scalar IDCT) | `1.4 ms / 2.2 ms` | 32-sample batched SPU2, butterfly SIMD IDCT/CSC, lazy IOP horizon, LBA readahead |
| **Total Emulation Thread Time** | **`225–370 ms`** | **`10.2 ms` mean / `≤ 15.6 ms` P95** | **Sustained `59.94 fields/s` across general mid-tier mobile and desktop hardware** |

---

### 1.4 Root-Cause Bottleneck Analysis

#### A. Near-Zero 3D GS Compute Coverage & CPU Software Replay
In `Raster::defer` ([`batch.rs`](../crates/gpu-hal/src/gs/batch.rs)) and [`ps2_gs_draw.comp`](../crates/gpu-hal/shaders/ps2_gs_draw.comp):
1. **Strict 3D Rejection:** `defer()` returns `false`—falling back to `self.checkpoint(); self.primitive(...)` on the CPU—whenever:
   - Depth writes are active (`test & 65536 != 0 && (test >> 17 & 3 != 1 || zbuf >> 32 & 1 == 0)`), rejecting **100% of Z-tested/Z-writing 3D geometry**.
   - Gouraud shading has differing vertex colors (`prim & 8 != 0 && v.iter().any(|p| p.rgba != v[2].rgba)`), rejecting **100% of smooth-shaded 3D triangles**.
   - Perspective or non-copy texturing is enabled (`prim & 16 != 0` unless `sprite_copy` matches an axis-aligned, unmodulated `PSMCT32` sprite), rejecting **100% of `STQ` 3D textured triangles and `PSMT4`/`PSMT8`/`PSMCT16` UI sprites**.
   - Fog (`prim & 32 != 0`), lines (`kind == 1 | 2`), or 16-bit framebuffers (`fb.format > 1`) are active.
2. **Destructive CPU `checkpoint()` Cascades:** Every rejected primitive, `HOST->LOCAL` texture upload (`upload()`), `LOCAL->LOCAL` blit (`0x53`), or `1024`-record capacity/FBP boundary calls `checkpoint()`, which **replays all previously deferred GPU records in scalar software on the CPU** and clears `self.batch`.
3. **End-of-Field Stalls & Dirty-Page Uploads:** Virtually all retail rendering executes on the CPU (`f64` barycentrics, `f32` `STQ` divides, swizzled `vram` reads/writes via `obelisk-gs` in [`worker.rs`](../crates/gpu-hal/src/gs/worker.rs)). At VBlank, `stage_gs` waits on `finish_scanout`, copies up to 4 MiB of dirty 8 KiB VRAM pages into mapped GPU memory, and dispatches `ps2_gs_bin`/`ps2_gs_draw` inside `frame()` with zero mid-field overlap.

#### B. Severe `2-Tick` Board Scheduler Fragmentation & `WaitLoop` Overhead
In `Board::device_deadline` ([`scheduler.rs`](../crates/obelisk-core-psx/src/ps2/scheduler.rs)):
1. **`2-Cycle` Grant Collapse:** Any active DMA state outside `only_vif1` or `path3_stream`—including `VIF0` (`Ch0`), `SPR` (`fromSPR`/`toSPR` `Ch8`/`Ch9`), `MFIFO`, simultaneous `VIF1` + `GIF`, `SIF0`/`SIF1` (`Ch5`/`Ch6`), `IPU` (`Ch3`/`Ch4`), and `GIF PATH3` `IMAGE` texture uploads (`Gif::can_stream` requires `self.mode != 2`)—falls back to `bus = 2 - (self.credit & 1)` (**1 or 2 EE cycles per scheduler turn**).
2. **`8–32` Cycle Caps on Fast Paths:** `vif_source` clamps `n = (count - 1).min(4)` (`8` EE cycles), `path3_grant` clamps to `8 - self.credit` whenever IOP cannot defer, and `vu0.running || vu1.running` clamps grants to `16` (or `32`) EE cycles, yielding `600,000` to `2,000,000+` scheduler turns per field.
3. **`WaitLoop` Blindness & `1.4 KiB` Clones:** `WaitLoop::step` ([`wait.rs`](../crates/cpu-r5900/src/wait.rs)) refuses to run when `budget < 4`, probes only once every 64 attempts (`attempts & 63 != 0`), resets on `dma_writes`, and executes `self.clone()` (`> 1.4 KiB` including `[u128; 32]` GPRs, 48 TLB entries, and 64-entry `Translations`) per probe.

#### C. `cpu-r5900` Per-Instruction Decode, TLB Boxing, and Software `sqrt`
1. **No Decoded Instruction Cache:** `Cpu::run_burst` ([`lib.rs`](../crates/cpu-r5900/src/lib.rs)) fetches raw 32-bit words and re-decodes via nested `match op`/`match func` tables every cycle, updates `self.pc`/`self.next_pc`/`self.delay` in memory, and writes `self.gpr[0] = 0` after every instruction.
2. **Per-Access Translation & `Option<u128>` Widening:** Every scalar `LW`/`SW`/`LD`/`SD` traverses `transfer::<true>` → `cop0.cached` → `bus.local_ram` → `Option<u128>`, paying tag hashing and 128-bit return values for 8/16/32-bit loads.
3. **`COP1` & `MMI`:** `float::sqrt` ([`float.rs`](../crates/cpu-r5900/src/float.rs)) runs 6 sequential software `f64` divisions (`y = (y + x / y) * 0.5`), and [`mmi.rs`](../crates/cpu-r5900/src/mmi.rs) executes 128-bit parallel integer operations in scalar loops.

#### D. Scalar `f64` 4-Lane `VuCore`, Uncached `VU0`, and Scalar `VIF` Unpacking
1. **Uncached `VU0`:** [`scheduler.rs`](../crates/obelisk-core-psx/src/ps2/scheduler.rs) executes `VU0` microcode via `vu0.step_scalar()`, decoding raw bytes from scratch every cycle without an `AccessCache`.
2. **Scalar `f64` VU Lanes & Pipeline Churn:** `VuCore::run_cached` ([`vu.rs`](../crates/cpu-r5900/src/vu.rs)) shifts `[Flags; 3]` and `[u128; 3]` arrays in memory every cycle, copies `self.vf[dst]` twice, clears `vi[0]`/`vf[0]` unconditionally, and unpacks all 4 lanes to `f64`.
3. **Word-by-Word `VIF` `UNPACK`:** `Vif::word` ([`vif.rs`](../crates/obelisk-core-psx/src/ps2/vif.rs)) unpacks streams one 32-bit word and one scalar lane (`c % D`) at a time.

#### E. Per-Sample `SPU2` Mixing & Scalar $O(N^3)$ `IPU` Video Decode
1. **`SPU2`:** `Spu2::mix` ([`spu2.rs`](../crates/audio-spu/src/spu2.rs)) mixes 1 sample frame at a time (`800` calls/NTSC field), repacking 48 `NAX` registers and checking IRQ addresses even when `CTRL.IRQ == 0`.
2. **`IPU`:** `ipu::idct` ([`ipu.rs`](../crates/obelisk-core-psx/src/ps2/ipu.rs)) performs 512 scalar multiplies per 8×8 block (`3.44M` multiplies per `640×448` video frame) without a DC-only shortcut or SIMD butterfly transform, followed by scalar per-pixel `colour()`.

---

## 2. Locked Architectural Decisions (Cross-Platform & Device-General)

1. **Two-Tier GPU-Resident GS VRAM Lifecycle (Optimal on iOS Metal, Android Controlled Vulkan, and Generic Vulkan v5 Hosts):**
   - **`GsResidency::OnContextDestroy` (Default on iOS Metal V1/V2 and Vulkan v5 hosts supporting `GET_CONTROLLED_DESTROY`, including RetroPal / Yage on Android):** The 4 MiB swizzled GS VRAM buffer remains **100% GPU-resident across fields** with **zero per-field CPU↔GPU VRAM page copies** and **zero `obelisk-gs` CPU worker thread**. GPU→CPU synchronization occurs strictly on: (a) guest `LOCAL->HOST` (`TRXDIR == 1`) downloads for the intersecting page range, (b) `retro_serialize` save-state capture, or (c) `before_vulkan_destroy` surface teardown before Android context recreation.
   - **`GsResidency::BeforeFrontend` (Automatic fallback on third-party Vulkan v5 hosts without `GET_CONTROLLED_DESTROY`):** 100% of GS draws, `HOST->LOCAL` uploads, and `LOCAL->LOCAL` blits still execute on GPU compute (with `obelisk-gs` disabled), while a 512-bit (`[u64; 8]`) GPU-written page mask copies back *only dirty 8 KiB pages* from `DEVICE_LOCAL | HOST_VISIBLE | HOST_CACHED` mapped memory into `gs.vram` when a draw slot's fence retires—guaranteeing crash-free context recovery on any Libretro frontend.

2. **Bit-Exact Scoped-FPCR ARM64 NEON VU & COP1 Arithmetic (`aarch64` + Portable Fallback):**
   - On `aarch64` (all Android `arm64-v8a` and iOS devices), enter `VuCore::run_cached` and `Cpu::run_burst` with a stack RAII `FpcrGuard` that sets `FPCR.FZ = 1` (flush subnormals to zero) and `FPCR.RMode = 0b11` (`RZ`, round-toward-zero) once per burst (~2–4 ns overhead) and restores the caller's exact `FPCR` on `Drop` (including before any callback or unwind).
   - Execute `MADD`/`MSUB` as **unfused** `vmulq_f32` followed by `vaddq_f32`/`vsubq_f32` under `FZ + RZ` so intermediate product truncation matches PS2 hardware bit-for-bit on all normal lanes, while a 2-instruction NEON exponent guard routes boundary exponents (`0` or `>= 254` / near-overflow products, `< 0.1%` of vectors) to the portable `f64` `unpack`/`pack` oracle.
   - All other architectures (`x86_64`, `armv7`, `i686`) compile seamlessly to the portable implementation so every target in `scripts/build.sh cross` remains bit-exact.

3. **Hardware-Agnostic Device Generality:**
   - Zero SoC-, driver-, or title-specific branches. All Vulkan compute shaders target baseline Vulkan 1.1 / SPIR-V 1.0 limits (`64`-thread workgroups, `≤ 4 KiB` workgroup shared memory—well within the `16 KiB` Vulkan minimum guarantee across Adreno, Mali, PowerVR, Xclipse, Apple, AMD, Intel, NVIDIA, and SwiftShader) and query runtime memory/subgroup properties dynamically.

---

## 3. Phased Optimization Plan

### Target Acceptance Criteria (All Devices, Mid-Tier Mobile Baseline)

| Metric | Target Criterion |
| :--- | :--- |
| **NTSC Cadence** | Sustained `59.94 fields/s` (`P95 ≤ 16.0 ms`, `P99 ≤ 17.5 ms` on mid-tier mobile) |
| **PAL Cadence** | Sustained `50.00 fields/s` (`P95 ≤ 19.0 ms`, `P99 ≤ 20.5 ms` on mid-tier mobile) |
| **Audio Integrity** | Zero sustained `48 kHz` SPU2 underruns over 15-minute continuous load |
| **Memory Footprint** | `< 250 MB` total application RSS; `0` warm-loop core heap allocations |
| **Correctness** | Bit-exact / differential parity against portable scalar EE, VU, IPU, and `gs::Reference` across all 8 retail replays and all 16 build targets |

---

### Stage 1 — Precision Per-Subsystem Attribution & Bimodal Trace Telemetry
**Priority: Critical**

Extend [`trace.rs`](../crates/obelisk-core-psx/src/playstation/trace.rs) (`Window::ps2`) and [`profile.rs`](../crates/obelisk-core-psx/src/ps2/profile.rs) using fixed-size, zero-allocation counters:
1. **Scheduler & EE:** Total turns, grant-size histogram (`≤2`, `3..=8`, `9..=32`, `>32` EE ticks), burst exit reasons (deadline, MMIO by device, COP2 interlock, TLB miss, exception), `WaitLoop` probes, cache hits, and skipped ticks.
2. **Vector & Stream Units:** `VU0`/`VU1` micro-cycles retired, `XGKICK` stalls, `DMAC` quadwords per channel (`Ch0..Ch9`) and grouped vs. single-QW steps, `VIF` fast-path vs. scalar `UNPACK` quadwords, `IPU` macroblocks.
3. **IOP & SPU2:** IOP bursts, deferred ticks, `SIF` packets, `SPU2` batched sample blocks.
4. **GS & GPU Submission:** Primitives executed on GPU compute vs. CPU fallback (by reason), sub-pass hazard barriers inserted, staged upload bytes, dirty readback bytes, GPU bin/draw/scanout timestamps, and host fence-wait µs on Vulkan and Metal.
5. **Bimodal Percentile Split:** Report `p50`/`p95`/`p99` separately for active-draw fields (`draws > 0`) and idle VBlank fields (`draws == 0`).

**Exit Gate:** Full subsystem attribution table across all 8 retail scenes establishing exact host and GPU costs.

---

### Stage 2 — Full GPU-Resident GS Compute Pipeline on Vulkan & Metal
**Priority: Critical (Largest Single Gain — Eliminates ~40–75% of Active-Field Host Cost)**

```mermaid
flowchart LR
    GIFStream["GIF Primitives + HOST->LOCAL Uploads + LOCAL->LOCAL Blits"]
    Setup["Host Command Encoder & 512-Page Hazard Tracker"]
    Slot["Multi-Slot GPU Command & Upload Ring (8,192+ Records/Slot)"]
    CoarseBin["Pass 1: Coarse/Fine Tile Binning & Primitive Setup"]
    TileDraw["Pass 2: Ordered Tile Compute (Color + Z + STQ + CLUT + Blend)"]
    VRAM["GPU-Resident 4 MiB Swizzled GS VRAM Buffer"]
    Scanout["Pass 3: CRTC Dual-Circuit Scanout / Deinterlace"]

    GIFStream --> Setup
    Setup -- "Disjoint pages: append to open sub-pass" --> Slot
    Setup -- "FB->Texture / CLUT page overlap: emit GPU compute barrier" --> Slot
    Slot --> CoarseBin --> TileDraw --> VRAM --> Scanout
```

1. **GPU-Resident 4 MiB GS VRAM & Intra-Field Multi-Slot Queuing:**
   - Implement the two-tier `GsResidency` lifecycle (`OnContextDestroy` / `BeforeFrontend`) across [`playstation_vulkan.rs`](../crates/obelisk-core-psx/src/playstation_vulkan.rs), [`ps1.rs`](../crates/gpu-hal/src/vulkan/ps1.rs), and [`metal.rs`](../crates/gpu-hal/src/metal.rs).
   - Encode `HOST->LOCAL` texture transfers (`HWREG` / `GIF IMAGE`) into a bounded staging ring applied in guest command order on the GPU, and execute `LOCAL->LOCAL` blits (`TRXDIR == 2`) in a compute kernel—eliminating CPU `checkpoint()` calls on uploads and blits.
   - Flush open GPU command slots mid-field at `4,096–8,192` records or `512 KiB` staged upload volume so mobile GPUs rasterize asynchronously in parallel with EE/VU execution rather than waiting until `frame()` at VBlank.
   - Disable spawning the `obelisk-gs` CPU worker thread ([`worker.rs`](../crates/gpu-hal/src/gs/worker.rs)) whenever hardware Vulkan or Metal GS compute is active (`Output::Software` retains `obelisk-gs`).

2. **Complete Retail 3D & 2D GS Shader Coverage (`ps2_gs_draw.comp` & Metal):**
   - **Depth Buffer:** `PSMZ32`, `PSMZ24`, `PSMZ16`, `PSMZ16S` testing (`NEVER`, `ALWAYS`, `GEQUAL`, `GREATER`) and `ZMSK` writes. Because one lane processes pixel `(x, y)` sequentially in guest primitive order within its `16×16` tile, even aliased color/depth pages resolve deterministically without atomics.
   - **Interpolation & Primitives:** Gouraud `RGBA` (`IIP=1`), `FOG` (`FGE=1`), perspective-correct `STQ` (`S/Q`, `T/Q`) and fixed `UV`, plus `POINT`, `LINE`, `LINESTRIP`, `TRIANGLE`, `TRISTRIP`, `TRIFAN`, and `SPRITE`.
   - **All Retail Formats & CLUTs:** `PSMCT32`, `PSMCT24`, `PSMCT16`, `PSMCT16S` framebuffers and textures; paletted `PSMT8`, `PSMT4`, `PSMT8H`, `PSMT4HL`, `PSMT4HH` with live `CSM1` and `CSM2` (`TEXCLUT`) lookups from swizzled GPU VRAM, `TEXA` alpha expansion, all `CLAMP` modes (`REPEAT`, `CLAMP`, `REGION_CLAMP`, `REGION_REPEAT`), nearest + 4-tap bilinear filtering, and `TFX` (`MODULATE`, `DECAL`, `HIGHLIGHT`, `HIGHLIGHT2`).
   - **Pixel Tests & Blending:** `ATST` + `AFAIL` (`KEEP`, `FB_ONLY`, `ZB_ONLY`, `RGB_ONLY`), `DATE`/`DATM`, full signed/overbright `ALPHA` blend equation, `COLCLAMP`, `PABE`, `FBA`, `SCANMSK`, and `DTHE`/`DIMX` 4×4 dithering.

3. **512-Page Hazard Splitting & Tile-GPU Efficiency:**
   - Track a 512-bit `written_pages: [u64; 8]` mask (color + Z pages) per open sub-pass. When a draw's sampled texture or CLUT page range intersects `written_pages` (render-to-texture or dynamic palette writes), insert a GPU compute pipeline barrier (`SHADER_WRITE → SHADER_READ | SHADER_WRITE`) and clear `written_pages` instead of falling back to CPU `checkpoint()`.
   - Precompute triangle edge equations, `1/area`, and `dZ`/`d(S,T,Q)`/`dRGBA`/`dFOG` screen gradients once per primitive in a 1D setup pass; use coarse `64×64` → fine `16×16` binning; cache active pixel `(color, z)` in registers across consecutive draws targeting the same `(FBP, ZBP)`; keep workgroup shared memory `≤ 4 KiB` for high occupancy across all mobile and desktop GPUs.

**Exit Gate:** `≥ 99.5%` of GS draws, uploads, and blits across all 8 retail scenes execute on GPU compute with `0` mid-field CPU `checkpoint()` replays, validated against `gs::Reference` across Vulkan and Metal.

---

### Stage 3 — Collapse Board Scheduler `2-Tick` Fragmentation & Zero-Copy `WaitLoop`
**Priority: Critical (~3×–4× Reduction in Board Coordination & Idle Spin Cost)**

```mermaid
flowchart TD
    Turn["Scheduler Turn Start"]
    Horizon["Compute Exact Next Observable Event Horizon (HBlank, EE/IOP Timer, IRQ, SIF)"]
    DMA["Active DMAC Channels?"]
    Slice["Batch Safe Multi-QW DMA Horizon (32-512 EE Ticks Across VIF0/1, GIF, SPR, SIF, IPU)"]
    Wait["EE at Cached / Detected WaitLoop PC?"]
    Skip["Fast-Forward EE Clock Directly to Horizon / DMA Completion (Zero Clone)"]
    Burst["Run Register-Resident EE Burst Across Full Horizon"]
    Advance["Advance Batched DMAC Slice + Lazy VU + Deferred IOP"]

    Turn --> Horizon --> DMA
    DMA -- "Yes" --> Slice --> Wait
    DMA -- "No" --> Wait
    Wait -- "Yes" --> Skip --> Advance
    Wait -- "No" --> Burst --> Advance
```

1. **Multi-Quadword Horizon Batching Across All Active DMAC Channels:**
   - Replace `bus = 2 - (self.credit & 1)` in [`scheduler.rs`](../crates/obelisk-core-psx/src/ps2/scheduler.rs) and [`dmac.rs`](../crates/obelisk-core-psx/src/ps2/dmac.rs) with exact safe multi-QW slice bounds (`16–256` QWs = `32–512` EE ticks, bounded by `QWC`, tag `IRQ`, timer/HBlank deadline, and FIFO space):
     - **`VIF0` & `VIF1` (`Ch0`, `Ch1`):** Lift `vif_source`'s `min(4)` cap; batch across non-stalling `UNPACK`/`NOP`/`STCYCL`/`STMOD`/`DIRECT` payloads up to the next `MSCAL`/`MSCNT`/`FLUSH*`/`MSKPATH3` or interrupt boundary.
     - **`GIF PATH3` (`Ch2`) Including `IMAGE` Mode:** Extend `Gif::can_stream` ([`gif.rs`](../crates/obelisk-core-psx/src/ps2/gif.rs)) to stream `mode == 2` (`IMAGE` texture uploads) in multi-QW bursts directly into GS staging whenever `PATH1`/`PATH2` are idle and `MSKPATH3` is clear.
     - **`SPR` (`Ch8`/`Ch9`) & `MFIFO`:** Batch scratchpad normal/slice/chain bursts, bounding `MFIFO` drain slices by `MADR`/`TADR` ring distance to `Ch8.MADR` so ring-empty `MEIS` triggers on the exact cycle.
     - **`SIF0`/`SIF1` (`Ch5`/`Ch6`) & `IPU` (`Ch3`/`Ch4`):** Drain/fill up to exact FIFO availability (`≤ 32` QWs for SIF, `≤ 8` QWs for IPU) per grant.
2. **Decouple `VU0`/`VU1` Microcode & Deferred `IOP` from `8–32` Tick EE Caps:**
   - Advance `VU0`/`VU1` across full microprogram horizons (bounded by remaining cycle budget or `XGKICK` stall) and synchronize lazily on EE `COP2`/`CFC2`/`CTC2`/`QMFC2`/`LQC2`/`SQC2` or `VIFn_STAT` reads instead of capping every EE burst to `16` ticks.
   - Allow EE+DMAC grants to span multi-IOP-tick windows (`up to 512–1,024` EE ticks) whenever `iop.can_defer` holds and no `SIF` edge wakes the IOP.
3. **Zero-Clone, PC-Cached `WaitLoop` Active During DMA:**
   - Replace `self.clone()` (`> 1.4 KiB` copy in [`wait.rs`](../crates/cpu-r5900/src/wait.rs)) with a `≤ 128`-byte stack `ProbeDelta` recording up to 4 written GPRs, `HI`/`LO`, and watched addresses against `&self`.
   - Cache verified spin-loop descriptors in a 16-entry direct-mapped table keyed by `(phys_pc, page_generation)` so polling loops on `CHCR.STR`, `GIF_STAT`, `VIF1_STAT`, `GS_CSR`, and kernel semaphores engage on the **first** turn without a 64-attempt delay and survive unrelated DMA RAM writes.

**Exit Gate:** Scheduler turns/field drop below `15,000`, `WaitLoop` skips `> 95%` of spin-wait ticks, and single-step differential boundary checks pass 100%.

---

### Stage 4 — High-Throughput JIT-less `cpu-r5900` Interpreter & Direct Page Pointers
**Priority: Very High (~2.0×–2.5× EE Core Instruction Throughput)**

1. **Pre-Decoded Page Instruction Cache (`DecodedOp`):**
   - Cache compact 8-byte `DecodedOp { op: FlatOp, rs: u8, rt: u8, rd: u8, imm: i16 }` entries in a fixed-size page-indexed cache (e.g., 64 hot 4-KiB code pages = 256 KiB active decoded instructions) validated against a `[u32; 8196]` physical-page generation table incremented only on stores/DMA writes to that page.
   - Map `rd == 0` destinations to no-op write variants at decode time so `self.gpr[0] = 0` is never stored in the retirement loop.
2. **Register-Resident Burst State & Direct Host Data-TLB Pointers:**
   - Hold `pc`, `next_pc`, `delay_pc`, and `remaining_cycles` in local variables throughout `run_burst`.
   - Maintain a 4-entry load / 4-entry store hot data-TLB cache `(vpage_tag, host_page_ptr, page_idx)` on `Cpu` covering mapped/unmapped 32 MiB RAM and 16 KiB Scratchpad (`0x7000_0000`), executing aligned 8/16/32/64/128-bit accesses via direct little-endian pointer loads/stores without `Option<u128>` boxing.
3. **Hardware `COP1` Fast Paths & SIMD `MMI`:**
   - Replace the 6-division Newton-Raphson loop in `float::sqrt` ([`float.rs`](../crates/cpu-r5900/src/float.rs)) with hardware `f64::sqrt()` + PS2 clamping, and execute normal-exponent `COP1` `f32` operations under the scoped burst `FpcrGuard` on `aarch64` with `f64` oracle fallback on boundary exponents.
   - Accelerate 128-bit integer `MMI` ops ([`mmi.rs`](../crates/cpu-r5900/src/mmi.rs)) with `#[cfg(target_arch = "aarch64")]` NEON intrinsics (`PADD*`, `PSUB*`, `PMAX*`, `PMIN*`, `PEXT*`, `PPAC*`, `PAND`/`POR`/`PXOR`/`PNOR`, shifts), differentially tested against the portable scalar `mmi.rs` oracle.

**Exit Gate:** `≥ 2.0×` raw EE instruction throughput with bit-identical guest register/memory traces against `step_scalar`.

---

### Stage 5 — Bit-Exact Guarded NEON `VuCore` (`VU1` & `VU0`) & Bulk `VIF` Unpacking
**Priority: Very High (~3×–5× Vertex, Animation & Geometry Speedup)**

1. **Shared `AccessCache`, Ring-Indexed Pipeline, and Dead-Flag Elision (`VU0` & `VU1`):**
   - Attach a 512-entry `AccessCache` (`4 KiB / 8 B`) to `VU0` so `VU0` microprograms run through `run_cached` instead of `step_scalar()`.
   - Replace per-cycle `[Flags; 3]` and `[u128; 3]` array shifts in [`vu.rs`](../crates/cpu-r5900/src/vu.rs) with a 2-bit ring cursor `(cycle & 3)`, avoid redundant `self.vf[dst]` copies when upper/lower destinations differ, guard `dst == 0` writes, and elide intermediate `MAC`/`STATUS` flag packing inside basic blocks where flags are overwritten >4 cycles before any flag read or block exit.
2. **Bit-Exact Guarded ARM64 NEON `float32x4_t` Vector Execution:**
   - Under the scoped burst `FpcrGuard` (`FZ=1, RMode=RZ`), check 4-lane exponent bounds in 2 NEON integer instructions:
     - **Fast Path (`> 99.9%` of vectors):** Run 4-lane NEON (`vaddq_f32`, `vsubq_f32`, `vmulq_f32`, unfused `vmulq_f32`→`vaddq_f32` for `MADD`, `vmaxq_f32`, `vminq_f32`, `vcvtq_s32_f32`, `vcvtq_f32_s32`) for both VU microcode and EE `COP2` macro instructions, deriving `S`/`Z` flags with vector compares.
     - **Boundary Fallback (`< 0.1%` of vectors):** Fall back to the exact `f64` `unpack`/`pack` oracle whenever any lane has exponent `0` or `>= 254` (or near-overflow product), preserving bit-exact PS2 clamping and exponent-`255` semantics.
   - Replace software `float::sqrt` in VU `SQRT`/`RSQRT` with hardware `fsqrt`.
3. **Bulk Contiguous & SIMD `VIF` `UNPACK` / `DIRECT` Fast Paths:**
   - Add whole-packet fast paths in [`vif.rs`](../crates/obelisk-core-psx/src/ps2/vif.rs) for unmasked, contiguous (`CL >= WL`) `V4-32` (`[u128]` slice copy), `V3-32`/`V2-32` (modulo-free pack loop), `V4-16`/`V2-16`/`V4-8`/`V4-5` (NEON `vmovl` sign/zero widening), and multi-quadword `DIRECT`/`DIRECTHL` transfers to `GIF PATH2`.

**Exit Gate:** `3×–5×` reduction in `VU1` + `VU0` + `VIF` host CPU cost across 3D workloads with bit-exact `VF`/`VI`/VU-RAM parity against the scalar VU oracle.

---

### Stage 6 — Batched `SPU2`, Butterfly SIMD `IPU` Decode, and Lazy `IOP` Horizon
**Priority: High (~3×–6× Audio, IOP & FMV Decode Speedup)**

1. **Multi-Sample `SPU2` Block Mixing & SIMD Audio Kernels:**
   - Advance `SPU2` lazily in **`16–64` sample blocks** (up to the 256-sample AutoDMA half-buffer edge or IOP MMIO access) in [`iop_bus.rs`](../crates/obelisk-core-psx/src/ps2/iop_bus.rs) and [`spu2.rs`](../crates/audio-spu/src/spu2.rs).
   - Bypass per-sample IRQ address checks when `CTRL.IRQ == 0` (or when `IRQA` is outside active voice/reverb bounds), compute `NAX` lazily on IOP MMIO read, and vectorize 4-tap Gaussian interpolation + stereo reverb FIR filters.
2. **DC Shortcut + Separable Butterfly SIMD `IPU` IDCT & YCbCr-to-RGBA CSC:**
   - Add a DC-only fast path (`coef[1..64] == 0`) in `ipu::idct` ([`ipu.rs`](../crates/obelisk-core-psx/src/ps2/ipu.rs)) and replace the 512-multiply scalar matrix loop with a separable 1D integer butterfly IDCT (`aarch64` NEON `int16x8_t`/`int32x4_t` + portable butterfly fallback) and 16-pixel-wide SIMD BT.601 YCbCr → RGBA32 / dithered RGB16 conversion in `Ipu::colour`.
3. **Extended `IOP` Deferral & Sequential Sector Prefetch:**
   - Widen `Iop::can_defer` + IOP `WaitLoop` to sleep idle IOP loops up to the exact minimum hardware deadline (`timers`, `cdvd`, `iop_dma`, `spu2_autodma`), and add a 16-sector (`32 KiB`) sequential `User2048` readahead window so streaming DVD titles avoid per-sector VFS syscall stalls.

**Exit Gate:** Combined `IOP` + `SPU2` + `IPU` + `CDVD` host time `< 2.2 ms/field` across all 8 scenes, with bit-exact PCM and IDCT conformance tests passing.

---

### Stage 7 — Cross-Platform & Sustained Thermal Qualification
**Priority: Mandatory Before Rollout**

| Qualification Dimension | Requirement Across All Supported Platforms |
| :--- | :--- |
| **Build & Target Generality** | Clean `scripts/build.sh check` and `scripts/build.sh cross` across all 16 supported target triples (Android, iOS, tvOS, macOS, Linux, Windows; `aarch64`, `armv7`, `x86_64`, `i686`) |
| **Vulkan v5 Portability** | Zero validation errors; verified on tile-based mobile GPUs (Adreno, Mali, Xclipse) and immediate-mode desktop/software GPUs under both `OnContextDestroy` and `BeforeFrontend` residency |
| **iOS / macOS Metal** | Verified on RetroPal `Metal V2` queued submission and `Metal V1` synchronous fallback within `< 250 MB` total RSS |
| **Sustained Pacing & Thermal Stability** | 15-minute continuous gameplay soak maintaining `59.94` (NTSC) / `50.00` (PAL) fields/s (`P95 ≤ 16.0 ms` NTSC / `≤ 19.0 ms` PAL), zero audio underruns, and `0` warm allocations |
| **Lifecycle & State Integrity** | Cold BIOS boot, DualShock rumble, memory card persistence, disc swaps, Vulkan surface destroy/recreate, and deterministic `PS2S` save-state round-trips |

---

## 4. Differential Verification & Recommended Execution Order

Every candidate follows a strict isolate-verify-measure loop:
1. Measure the 8-scene baseline (separating active-render vs. idle-VBlank field percentiles).
2. Implement one isolated candidate while preserving the portable scalar reference oracle (`step_scalar`, scalar `VuCore`, scalar `mmi`/`ipu`, `gs::Reference`).
3. Pass synthetic boundary + differential oracle tests (stalls, aliasing, exponent `0`/`255` edges, ring wraparound, interrupts, save/restore).
4. Verify all eight retail gameplay replays for picture, VRAM, PCM and end-state parity. Time both orders. For any repeatable regression, isolate the first divergent event or extra work, repair the affected path, add a focused regression test and repeat the entire comparison.

| Order | Stage | Priority | Expected Active-Field Trajectory (Mid-Tier Mobile Equivalent) |
| :---: | :--- | :--- | :--- |
| **1** | **Stage 1:** Per-subsystem `PS2Trace` & bimodal active/idle telemetry | Critical | Establishes exact per-scene host/GPU attribution (`~220–320 ms` active baseline) |
| **2** | **Stage 2:** Full GPU-resident GS compute (Vulkan & Metal) + two-tier residency | Critical | `~220–320 ms` → `~85–125 ms` (eliminates CPU 3D rasterization & dirty-page copies) |
| **3** | **Stage 3:** Multi-QW DMAC/VIF/GIF/SPR horizon batching + zero-clone `WaitLoop` | Critical | `~85–125 ms` → `~32–45 ms` active; `~14 ms` → `< 3.5 ms` idle |
| **4** | **Stage 4:** `cpu-r5900` `DecodedOp` page cache + direct TLB pointers + SIMD `MMI` | Very High | `~32–45 ms` → `~20–28 ms` |
| **5** | **Stage 5:** `VU0` `AccessCache` + bit-exact `FpcrGuard` NEON `VuCore` + SIMD `VIF` | Very High | `~20–28 ms` → `~12–17 ms` |
| **6** | **Stage 6:** Batched 32-sample `SPU2` + butterfly SIMD `IPU` IDCT/CSC + lazy `IOP` | High | **`10–15.5 ms` (`P95 ≤ 16.0 ms` NTSC / `≤ 19.0 ms` PAL)** |
| **7** | **Stage 7:** Cross-target build, lifecycle, and sustained thermal qualification | Mandatory | Production sign-off across mobile and desktop targets |
