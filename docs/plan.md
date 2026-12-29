# PlayStation 2 Optimization Plan: Sustained 60 FPS Across Devices

> **Proposal & Checkpoint Status (2026-12-29).** Read the
> [implementation review and test results](results.md) for the actual
> execution paths, correctness constraints and measured costs. The projected
> multipliers below are hypotheses. When a replay exposes a regression,
> reproduce it, correct the affected path and retest all eight.
>
> **Checkpoint summary:**
> - **GS draw kernel** [shares fragment shading and integer interpolation](results.md#sharing-the-gs-fragment-shader). The Vulkan module shrank by 66% and Metal source by 69%. Measure pipeline creation and field times on physical GPUs.
> - **GS texture filtering** [shares coordinates across neighboring texels](results.md#texture-coordinates-in-the-gs-draw-kernel). Axis calculations fell by 39–49% across two short scenes. Texture word counts held steady. Check field times and shader size on hardware.
> - **EE debug registers** [keep separate breakpoint addresses, masks and data](results.md#ee-breakpoint-register-transfers). Check writable bits, comparator timing and exceptions on hardware.
> - **VU arithmetic** [reuses a scalar multiplier across four lanes](results.md#shared-multipliers-in-the-vector-units). Instruction counts fell in isolated programs. Repeat the gameplay comparison with GPU drawing on hardware.
> - **IOP cache control** [keeps the configuration word separate from boot ROM](results.md#iop-cache-control-and-boot-rom). Verify bit behavior on hardware. Instruction cache validity, refills and timing remain open.
> - **GS display** [shares reads across circuits and packed pixels](results.md#packed-display-reads). Test the complete presentation path on hardware with filters on and off. CPU instruction counts and shader load counts cannot predict a field deadline.
> - **Vector instruction groups** now [skip setup when too few cycles remain](results.md#vector-instructions-near-the-end-of-a-grant). Verify the effect on field delivery with GPU drawing.
> - **Serial transfers** now [wait for START and available FIFO space](results.md#serial-transfers-and-the-start-command). Check serial clock rates, acknowledgment timeouts and interrupt ordering on hardware. Test simultaneous card and pad transfers.
> - **GS uploads** now [reuse an idle transfer decision](results.md#page-checks-during-gs-transfers). Measure uploads with device rendering and presentation before projecting any gain to phones.
> - **Delivery** still misses the field budget. In [six rounds per scene](results.md#field-delivery-with-portable-arithmetic) CPU runs missed 1,473 of 1,920 deadlines. [Threaded GS processing](results.md#processing-gs-commands-on-another-thread) raised throughput in 43 of 44 CPU pairs but missed four more deadlines overall. Repeat with GPU drawing before changing Decision 1.
> - **Vector unit stops** now [distinguish reset, force break and D or T interrupts](results.md#vector-unit-stops-and-resets). Verify simultaneous requests and restart behavior on hardware.
> - **DMA priority** now [honors channel enables and priority changes from tags](results.md#dma-priority-and-chain-tags). Verify the grant boundary for simultaneous requests on a console.
> - **VU memory** now [decodes full quadword transfers separately](results.md#full-quadword-transfers-in-vu-microcode). About 73% of sampled VU1 quadword transfers used all four lanes. The isolated measurements were mixed. Compare on hardware.
> - **DMA setup** now [uses EE bursts with the 128-tick IOP limit](results.md#idle-dma-setup-with-the-standard-iop-limit). All remaining interrupt clears in the sample affected enabled requests. Keep those boundaries precise.
> - **Antialiased lines and triangles** can use the [device kernel](results.md#aa1-edges-on-the-compute-backend). In 129 startup fields this removed 906 mid-field resolves. Check subpixel precision on a console and measure delivery on a physical GPU. The eight short gameplay samples did not request these edges.
> - **Aligned VIF uploads** now [finish in the packet decoder](results.md#aligned-vif-packet-ends) when no interrupt can fire. Across eight scenes 96.5% of UNPACK words used this path. Profile the remaining partial and interrupting transfers before widening the rule.
> - **VIF decoding** now covers [narrow vectors and row arithmetic](results.md#vif-row-arithmetic-and-narrow-vectors). Check actual GPU delivery on hardware.
> - **VIF1 uploads** now [recover prediction length gradually](results.md#recovering-after-upload-conflicts). The eight short replays spent fewer cycles on failed predictions. Check the extra window starts in Tenchu and Fullmetal Alchemist 3 on hardware.
> - **Elementary functions** now match [193 of 208 hardware result lines](results.md#vu1-elementary-function-products). The public suite still matches 76 of 78 programs. More measurements of product rounding, roots and reciprocal estimates are needed.
> - **VU1 and PATH1** now [share the original quadword on the first cycle](results.md#first-cycle-path1-reads). This removed 47,975 rewinds in the eight short replays. Later overlaps and VIF1 uploads still require separate checks.
> - **Field timing** in the [earlier CPU comparison](results.md#whole-field-timings-for-the-packet-decoder) varied by more than 3% in every scene. Both builds missed 1,441 of 1,920 deadlines. Use the [same firmware and inputs](results.md#checking-packets-from-power-on) to measure completed GPU pictures and audio delivery on hardware.
> - **Controller configuration** now [reports digital masks and rejects malformed packets](results.md#controller-mask-queries-and-command-boundaries). Check pressure selection and unplugging a controller during configuration on hardware.
> - **Memory cards** can [persist across probe boots](results.md#memory-card-file-round-trip). The [SIO2 terminator response](results.md#sio2-memory-card-terminator) follows the documented query format. A [save and fresh boot](results.md#in-game-memory-card-save) reached gameplay and responded to controls. Test later progress, nearly full cards, interrupted writes and frontend restarts. Keep independent backups for each run.
> - **Audio checks** now [detect held stereo samples](results.md#detecting-constant-audio-during-gameplay) even at a nonzero level. Distinguish a controller connection that opens a pause menu from a host playback underrun.
> - **Deadlines and sound** have [separate probe counters](results.md#field-delivery-and-ee-registers). Check queue backpressure, picture readiness and actual audio underruns separately on hardware. Trace the use of the data-cache miss counter before implementing cache events.
> - **EE multiplication** now [distinguishes the two operand orders](results.md#ee-multiplier-operand-order). The comparison matches 76 of 78 public test outputs. Collect more low-bit products and nonzero accumulator results on hardware before extending this inference to other units.
> - **GIF arbitration** now allows [PATH1 and DIRECT to interrupt PATH3 image uploads](results.md#intermittent-image-uploads). Compare simultaneous requests and pause counters on hardware. Check progress across the movie and arena transitions on every new boot.
> - **Firmware** maps [optional ROM1 and ROM2](results.md#firmware-module-banks) into both processors. Test additional regions and verify reads past the installed modules on hardware.
> - **USB** has an [empty host controller](results.md#usb-host-timing). Attached devices and transfer lists remain open.
> - **IOP subsystem bus** now [retains base and delay settings](results.md#iop-subsystem-bus-configuration). Verify reset values, remapping and wait states on hardware.
> - **Expansion** now models [an empty DEV9 bay and local iLink accesses](results.md#expansion-interfaces). Verify PHY timing, bus resets and register behavior against a physical console before implementing transfers.
> - **Multitaps** can route [eight controllers](results.md#multitap-routing). Verify simultaneous play and additional card sockets on hardware.
> - **Display feedback** now [writes to GS local memory on selected scanlines](results.md#gs-display-feedback). Verify interlaced fields and conversion rounding against hardware.
> - **Texture sampling** now includes explicit mip chains, part of automatic address generation and variable filtering for both STQ and fixed UV coordinates. [Retail and device dependency checks](results.md#gs-texture-sampling) cover the changes. Measure the cost of the remaining scalar blends before changing the draw record.
> - **Earlier saved-scene speed on the reference host with Metal:** seven of the eight scenes exceed full speed on average (`103–181%`), and *The Simpsons* reaches `48%`. Only *Tenchu* keeps its 95th percentile within the field budget. See the [Step 5 status](#step-5--post-gpu-scheduler-windowing-vif0--mfifo--conditional-ipu--spu2-simd) for what this means for phones.
> - **Completed & unit-verified (Phases 0–2, Steps 1–4, most of Step 5):**
>   - *Zero-overhead release replay & macOS Metal (`Phase 0`):* `OnceLock` startup caching for all `OBELISK_PS2_*` / `OBELISK_GS_TRACE` flags; release `--features reference` snapshot loading (`OBELISK_PS2_LOAD`), benchmarking (`OBELISK_PS2_BENCH`), and DualShock scripts without `ps2-debug`; headless macOS Metal GS compute and per-field GPU-vs-CPU scanout/VRAM verification (`OBELISK_PS2_METAL=1`, `OBELISK_PS2_VERIFY_GPU=1`) while keeping packaged `macos/obelisk_psx_libretro.dylib` free of `Metal.framework`.
>   - *GPU-resident GS memory with demand-only readback (`Phase 1`):* `GsBackend` + `GsResidency` (`OnContextDestroy` on Metal V1/V2 and controlled-destroy Vulkan v5; `BeforeFrontend` on other Vulkan hosts, where a batch stays in host memory until the CPU has its results); batches of up to `16,384` records and `64` passes, with at most `4,096` records per pass; full batches go to the device without a wait or a readback, and the CPU reads back only the pages that it needs.
>   - *Widened GS shader coverage & ordered GPU uploads (`Phase 2`):* 18-bit signed GS coordinates `[-65535, 65535]` (`STRIDE = 42` preserved, 64-bit `edge64` + 53-bit `ratio64`), perspective-textured `STQ` and overflow-free `UV` `SPRITE`, exact candidate-step DDA `LINE`/`LINESTRIP`, tight clamped `Pages::texture_region` bounds, read-only `ZMSK == 1` depth separation, and ordered `HOST -> LOCAL` uploads (`ps2_gs_upload.comp`). (`LOCAL -> LOCAL` GPU blits deprioritized after measuring `0` target-overlapping records across all 8 retail scenes.)
>   - *Exact bus loop, VU1 lead & IOP lead (`Stage 3` partial):* Busy-phase bus loop with `VU1` lead + undo log, grouped `VU0` interlock stalls, and up to `128`-tick (optionally `512`-tick) quiet-phase `IOP` lead (`iop_lead.rs`), verified against `OBELISK_PS2_LOCKSTEP=1` across all 8 games.
>   - *GPU parity and faster GPU drawing (`Steps 1–2`):* all 8 games pass `OBELISK_PS2_VERIFY_GPU=1` over 40 and 180 fields, with `256` and `64` draw lanes. Submissions never wait for their results, the host prepares one while the device runs another, and uploads send raw IMAGE words. One draw per field in *San Andreas* still runs on the CPU. GS device time is within the field budget in all 8 scenes.
>   - *VU1 lines (`Step 3`):* straight runs of up to 16 instruction pairs are decoded once, with their stalls, flags and hazards. A run is a chain of function calls, and the undo log saves each quadword once.
>   - *EE chains (`Step 4`):* static tables hold one function per operation, and each function calls the next. This replaces the decode cache. Data pages, `COP0`, interrupts and VU0 programs are handled inside a burst.
>   - *Longer windows and a GS thread (`Step 5`):* in five scenes the scheduler takes less than half as many turns per field as before. The `obelisk-gs` thread decodes the GIF packets, and builds and submits the GPU batches.
> - **Next queued items (see [Section 5](#5-detailed-end-to-end-next-steps-from-current-checkpoint-to-mid-tier-mobile-60-fps) for full end-to-end execution details):**
>   1. Keep the [power-on checks](results.md#power-on-and-hardware-checks) separate from saved gameplay. Recheck the movie skip after timing changes. Resolve the two remaining hardware test differences. Keep older replay references visible and check cold boots and newer arithmetic and texture changes against hardware.
>   2. [Replaying the rest of each VU1 prediction](results.md#recovering-after-upload-conflicts) found a future access in 6,164 of 6,168 upload conflicts. Keep the overlap checks. Measure time in register snapshots, recovery and short runs before considering a different prediction policy.
>   3. Measure the [opt-in VU1 worker](results.md#vu1-worker) with GPU drawing. The simulated gain has yet to be demonstrated.
>   4. `DMAC` and `INTC` register writes inside bursts, and a lower fixed cost per scheduler turn (Step 5).
>   5. Measure the [smaller draw kernel](results.md#sharing-the-gs-fragment-shader) on first and cached launches. Compare completed fields, GPU execution time and register pressure with `63fcbe8`.
>   6. Physical Android Vulkan and iOS Metal runs, including first launch and sustained thermal qualification (Step 7). No phone GPU has run these kernels.

## 1. Overall Architecture & End-to-End Assessment

Obelisk's PlayStation 2 implementation shares a single unified Libretro core (`obelisk_psx_libretro`), VFS/media layer, dual-console SPU/R3000A IOP foundation, and `gpu-hal` Vulkan v5 / RetroPal Metal V1–V2 presentation pipeline with PlayStation 1. The eight retail qualification routes have reached gameplay through firmware and disc boot. [Cold boots and saved replays](results.md#power-on-and-hardware-checks) cover different builds. They do not verify entire games, save compatibility, controller support in every mode or uninterrupted playback.

The core hardware-oriented architecture is sound and does **not** require a JIT, runtime code generation, per-device workarounds, or per-title hacks. Reaching sustained native field cadence (`59.94 fields/s` NTSC / `50.00 fields/s` PAL) across general hardware—including mid-tier mobile phones under a 2.5–3.5 W thermal envelope—requires eliminating five structural bottlenecks that currently dominate active-frame host cost:

1. **Near-zero 3D GS GPU compute coverage** (forcing almost all retail 3D draws onto scalar CPU software rasterization and dirty-page uploads).
2. **`2-tick` board scheduler grant fragmentation** (`600k–2M` scheduler turns per field and `1.4 KiB` `Cpu` clones in `WaitLoop`).
3. **Uncached R5900 instruction decode and per-access address translation** (`Option<u128>` widening on every scalar load/store and software Newton-Raphson `sqrt`).
4. **Scalar `f64` 4-lane VU execution, uncached `VU0` microcode, and word-by-word `VIF` unpacking**.
5. **Sample-by-sample `SPU2` mixing and scalar $O(N^3)$ `IPU` MPEG-2 IDCT / color conversion**.

*Measured on 26 December 2026:* all five are gone or much smaller, but by estimate a mid-tier phone would still miss native cadence. The [Step 5 status](#step-5--post-gpu-scheduler-windowing-vif0--mfifo--conditional-ipu--spu2-simd) explains why, and what the owner has to decide.

### 1.1 PS2 System Architecture

```mermaid
flowchart TD
    Frontend["Libretro Frontend (Presentation, Audio, Input, VFS)"]
    ABI["Libretro ABI + Vulkan v5 / Metal V1-V2 / Software"]
    Session["obelisk-core-psx Session & Content Detection"]
    Sched["PS2 Board Scheduler + Exact Bus Loop + WaitLoop"]

    EE["EE R5900 Instruction Chains + COP0 TLB + COP1 + MMI"]
    VU["VU0 & VU1 Decoded Lines + Speculative VU1 Lead"]
    DMAC["10-Channel DMAC + Guarded Multi-QW Windows + 16 KiB SPR"]
    VIF["VIF0 / VIF1 Bulk + Word Unpackers"]
    GIF["GIF Arbiter (PATH1 / PATH2 / PATH3 + IMAGE Stream)"]
    IPU["IPU MPEG-2 Decoder (DC Shortcut + Mirrored IDCT)"]
    IOP["IOP R3000A + 128-Tick Lead, 512 Optional + SIF + CDVD Readahead"]
    SPU2["Dual-Core SPU2 (32-Sample Lazy Block Mixing @ 48 kHz)"]

    GSBatch["obelisk-gs Thread: Packets → GS Batch (16,384 Draws, 64 Passes, 4 MiB IMAGE Data)"]
    GPUHAL["gpu-hal Compute Upload/Bin/Draw + Two Staging Regions + Scanout"]
    DemandSync["Demand-Only Dirty-Page Readback (Downloads, Fallbacks, Save/Destroy)"]
    GSSoft["obelisk-gs Thread: Software Rasterizer (Fallbacks, Output::Software)"]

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
    GSBatch -- "Ordered draws & HOST->LOCAL uploads" --> GPUHAL
    GPUHAL -- "gpu_unmirrored & needed_pages only" --> DemandSync --> GSSoft
    GSBatch -- "Pixel-order feedback / Output::Software" --> GSSoft
    GPUHAL --> Frontend
```

### 1.2 Component-by-Component Assessment (2026-12-26)

| Component | Key Source Files | Implementation | Remaining End-to-End Target |
| :--- | :--- | :--- | :--- |
| **GS Compute & Rasterizer** | [`batch.rs`](../crates/gpu-hal/src/gs/batch.rs), [`footprint.rs`](../crates/gpu-hal/src/gs/footprint.rs), [`draw.rs`](../crates/gpu-hal/src/gs/draw.rs), [`ps2_gs_draw.comp`](../crates/gpu-hal/shaders/ps2_gs_draw.comp) | Full 3D Z, Gouraud, fog, `STQ`/`UV`, CLUTs, 18-bit signed coords `[-65535, 65535]`, `STQ` sprites, DDA `LINE`/`LINESTRIP`, all color and depth formats as targets, draws that read their own target, uploads from raw IMAGE words, and earlier versions of a page within a pass (`16,384` records, `64` passes) | **Step 7:** Compile time and device time on phones. One feedback blur per field in *San Andreas* stays on the CPU |
| **GPU Submission & Residency** | [`ps1.rs`](../crates/gpu-hal/src/vulkan/ps1.rs), [`metal.rs`](../crates/gpu-hal/src/metal.rs), [`scanout.m`](../crates/gpu-hal/src/metal/scanout.m) | `GsBackend` + `GsResidency` (`OnContextDestroy` / `BeforeFrontend`), batches built and submitted on the `obelisk-gs` thread, two staging regions so that the host prepares one submission while the device runs another, Vulkan `HOST_CACHED` readback, Metal internal queue. Validated on desktop Vulkan drivers | **Steps 6–7:** Physical Adreno/Mali/Apple soak, and recovery after a failed submission |
| **Board Scheduler & Bus** | [`bus.rs`](../crates/obelisk-core-psx/src/ps2/bus.rs), [`scheduler.rs`](../crates/obelisk-core-psx/src/ps2/scheduler.rs), [`wait.rs`](../crates/cpu-r5900/src/wait.rs) | Exact busy-phase bus loop with `VU1` lead (`LEAD_LIMIT = 2,048`) + undo log, windows of up to `1,024` ticks that follow `VIF1` packets to the next interrupt, `128`-tick `IOP` lead (`512` optional) (`iop_lead.rs`), zero-clone 16-entry PC-cached `WaitLoop` | **Step 5:** `DMAC` and `INTC` register writes inside bursts, and a lower fixed cost per turn (about `650` host cycles). Guarded windows for `VIF0` (`Ch0`) and non-empty `MFIFO` rings only if a scene needs them |
| **DMAC, VIF & GIF** | [`dmac.rs`](../crates/obelisk-core-psx/src/ps2/dmac.rs), [`vif.rs`](../crates/obelisk-core-psx/src/ps2/vif.rs), [`gif.rs`](../crates/obelisk-core-psx/src/ps2/gif.rs) | Guarded multi-QW windows (`≤ 256` QWs) for `VIF1`, `GIF PATH3` (including `IMAGE`), and `SPR`; bulk unmasked `VIF` `UNPACK` (`62.5%` of retail words across `V2/3/4-32`, `V2/4-16`, `V4-8`, `V4-5`) | **Step 5:** Take a `VU1` lead back only if `VIF1` or `PATH1` really conflicts with it. Fewer 2-cycle grants on simultaneous `VIF0` / `MFIFO` / `MSKPATH3` transitions only if a scene needs them |
| **EE R5900 Core** | [`lib.rs`](../crates/cpu-r5900/src/lib.rs), [`burst.rs`](../crates/cpu-r5900/src/burst.rs), [`steps.rs`](../crates/cpu-r5900/src/steps.rs), [`float.rs`](../crates/cpu-r5900/src/float.rs), [`mmi.rs`](../crates/cpu-r5900/src/mmi.rs) | Chains of static step functions without decoded state, `256` direct page translations each for loads and stores, `COP0`, traps, interrupts and VU0 programs inside bursts, loop detection behind backward branches, hardware `f64::sqrt()`, vectorized `MMI` | About `45%` of the EE time goes into host jumps that were predicted wrongly. Fused pairs of operations would save an estimated `3%` |
| **VU1 & VU0** | [`vu.rs`](../crates/cpu-r5900/src/vu.rs), [`vu/issue.rs`](../crates/cpu-r5900/src/vu/issue.rs), [`vu/lanes.rs`](../crates/cpu-r5900/src/vu/lanes.rs) | Lines of up to 16 decoded pairs whose stalls, hazards and flags are known in advance, run as chains of operations; an undo log that saves each quadword once per mark; AArch64 NEON arithmetic in double precision | **Step 5:** Run VU1 on a thread of its own |
| **IOP & SPU2** | [`iop_lead.rs`](../crates/obelisk-core-psx/src/ps2/iop_lead.rs), [`iop_bus.rs`](../crates/obelisk-core-psx/src/ps2/iop_bus.rs), [`spu2.rs`](../crates/audio-spu/src/spu2.rs) | Multi-instruction IOP read-only loop skip, a lead of up to `128` ticks by default to the next device access with a RAM undo log, and 32-sample lazy `SPU2` block mixing | None planned. The IOP and SPU2 take at most `2.3%` of the emulation thread |
| **IPU Video** | [`ipu.rs`](../crates/obelisk-core-psx/src/ps2/ipu.rs) | DC-only shortcut, mirrored even/odd integer butterfly terms, and shared chroma rows across row pairs | **Step 5:** Add AArch64 NEON 1D butterfly IDCT + 16-pixel SIMD YCbCr→RGBA CSC if FMV scenes (*Robot Wars*, *FMA3*) remain IPU-bound after GPU offload |
| **Media & Save States** | [`tracks.rs`](../crates/obelisk-media/src/tracks.rs), [`mod.rs`](../crates/obelisk-core-psx/src/ps2/mod.rs) | 16-sector (`32 KiB`) sequential DVD readahead, 2-hunk CHD cache, deterministic `OBLKPS2` state format | **Steps 6–7:** Preserve byte-for-byte state compatibility across all optimizations and lifecycle transitions |

---

### 1.3 Baseline Measurements & Target Field Budget

Release measurements across the 8 archived gameplay scenes establish the baseline before optimization:

| Workload | Region / Cadence | Reference Rate | Reference Median | Reference P95 | Unique Pictures | Android ARM64 Emu Rate |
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

Half-rate (`30 fps` / `25 fps`) titles such as *Dragon Ball Z* (`265 / 600` unique pictures) alternate between an **idle VBlank-wait field** (`5.27 ms` on the reference host) and an **active 3D render field** (`85–122.49 ms` on the reference host). Full-rate (`60/50 fps`) and FMV titles such as *The Simpsons: Hit & Run* (`108.16 ms` median, `120.06 ms` P95) and *Robot Wars* (`91.85 ms` median) pay the active-render cost on **every field**.

Under a sustained 2.5–3.5 W mobile SoC thermal envelope, a mid-tier ARM64 big core sustains ~`0.35×–0.42×` the single-thread scalar throughput of a reference performance core:
- Current `85–122 ms` Reference active fields correspond to **`~210–320 ms` on a mid-tier phone** → requires a **14×–20× active-field host CPU reduction** (`< 5.5 ms` P95 on the reference host, `≤ 16.0 ms` P95 on mid-tier phones).
- Current `5.27 ms` Reference idle fields correspond to **`~13–15 ms` on a mid-tier phone** → requires a **3× idle-field reduction** (`< 4.5 ms` on mid-tier phones) to preserve thermal headroom.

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

### 1.4 Historical Root-Cause Bottleneck Diagnosis (Pre-Optimization Baseline)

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
   - **`GsResidency::BeforeFrontend` (Automatic fallback on third-party Vulkan v5 hosts without `GET_CONTROLLED_DESTROY`):** 100% of GS draws, `HOST->LOCAL` uploads, and `LOCAL->LOCAL` blits still execute on GPU compute (with `obelisk-gs` disabled), while a 512-bit (`[u64; 8]`) page mask limits the readback to *the 8 KiB pages that the device may have changed*. The batch stays in host memory after its submission, until the CPU has its results—guaranteeing crash-free context recovery on any Libretro frontend.
   - *Changed on 26 December 2026, for the owner to confirm:* the `obelisk-gs` thread stays when a GPU backend attaches. It no longer draws then. It decodes the GIF packets, builds the batches and submits them, which used to take `8–21%` of the emulation thread. Residency and copies are as described above. Without the thread, for example on a host that cannot start one, the emulation thread runs the same code.

2. **Bit-Exact Scoped-FPCR ARM64 NEON VU & COP1 Arithmetic (`aarch64` + Portable Fallback):**
   - On `aarch64` (all Android `arm64-v8a` and iOS devices), enter `VuCore::run_cached` and `Cpu::run_burst` with a stack RAII `FpcrGuard` that sets `FPCR.FZ = 1` (flush subnormals to zero) and `FPCR.RMode = 0b11` (`RZ`, round-toward-zero) once per burst (~2–4 ns overhead) and restores the caller's exact `FPCR` on `Drop` (including before any callback or unwind).
   - Execute `MADD`/`MSUB` as **unfused** `vmulq_f32` followed by `vaddq_f32`/`vsubq_f32` under `FZ + RZ` so intermediate product truncation matches PS2 hardware bit-for-bit on all normal lanes, while a 2-instruction NEON exponent guard routes boundary exponents (`0` or `>= 254` / near-overflow products, `< 0.1%` of vectors) to the portable `f64` `unpack`/`pack` oracle.
   - All other architectures (`x86_64`, `armv7`, `i686`) compile seamlessly to the portable implementation so every target in `scripts/build.sh cross` remains bit-exact.

3. **Hardware-Agnostic Device Generality:**
   - Zero SoC-, driver-, or title-specific branches. All Vulkan compute shaders target baseline Vulkan 1.1 / SPIR-V 1.0 limits (`64`-thread workgroups, `≤ 4 KiB` workgroup shared memory—well within the `16 KiB` Vulkan minimum guarantee across Adreno, Mali, PowerVR, Xclipse, Apple, AMD, Intel, NVIDIA, and SwiftShader) and query runtime memory/subgroup properties dynamically.
   - *Revised by the owner on 25 December 2026:* a kernel may use up to `256` threads where the device reports support, if it runs within the baseline limits on every other device. [`compile.py`](../crates/gpu-hal/shaders/compile.py) rejects a kernel whose default size exceeds `128` threads.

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
   - Disable spawning the `obelisk-gs` CPU worker thread ([`worker.rs`](../crates/gpu-hal/src/gs/worker.rs)) whenever hardware Vulkan or Metal GS compute is active (`Output::Software` retains `obelisk-gs`). *Superseded on 26 December 2026:* the thread stays and prepares the batches, see [Decision 1](#2-locked-architectural-decisions-cross-platform--device-general).

2. **Complete Retail 3D & 2D GS Shader Coverage (`ps2_gs_draw.comp` & Metal):**
   - **Depth Buffer:** `PSMZ32`, `PSMZ24`, `PSMZ16`, `PSMZ16S` testing (`NEVER`, `ALWAYS`, `GEQUAL`, `GREATER`) and `ZMSK` writes. Because one lane processes pixel `(x, y)` sequentially in guest primitive order within its `16×16` tile, even aliased color/depth pages resolve deterministically without atomics.
   - **Interpolation & Primitives:** Gouraud `RGBA` (`IIP=1`), `FOG` (`FGE=1`), perspective-correct `STQ` (`S/Q`, `T/Q`) and fixed `UV`, plus `POINT`, `LINE`, `LINESTRIP`, `TRIANGLE`, `TRISTRIP`, `TRIFAN`, and `SPRITE`.
   - **All Retail Formats & CLUTs:** `PSMCT32`, `PSMCT24`, `PSMCT16`, `PSMCT16S` framebuffers and textures; paletted `PSMT8`, `PSMT4`, `PSMT8H`, `PSMT4HL`, `PSMT4HH` with live `CSM1` and `CSM2` (`TEXCLUT`) lookups from swizzled GPU VRAM, `TEXA` alpha expansion, all `CLAMP` modes (`REPEAT`, `CLAMP`, `REGION_CLAMP`, `REGION_REPEAT`), nearest + 4-tap bilinear filtering, and `TFX` (`MODULATE`, `DECAL`, `HIGHLIGHT`, `HIGHLIGHT2`).
   - **Pixel Tests & Blending:** `ATST` + `AFAIL` (`KEEP`, `FB_ONLY`, `ZB_ONLY`, `RGB_ONLY`), `DATE`/`DATM`, full signed/overbright `ALPHA` blend equation, `COLCLAMP`, `PABE`, `FBA`, `SCANMSK`, and `DTHE`/`DIMX` 4×4 dithering.

3. **512-Page Hazard Splitting & Tile-GPU Efficiency:**
   - Track a 512-bit `written_pages: [u64; 8]` mask (color + Z pages) per open sub-pass. When a draw's sampled texture or CLUT page range intersects `written_pages` (render-to-texture or dynamic palette writes), insert a GPU compute pipeline barrier (`SHADER_WRITE → SHADER_READ | SHADER_WRITE`) and clear `written_pages` instead of falling back to CPU `checkpoint()`.
   - Precompute triangle edge equations, `1/area`, and `dZ`/`d(S,T,Q)`/`dRGBA`/`dFOG` screen gradients once per primitive in a 1D setup pass; use coarse `64×64` → fine `16×16` binning; cache active pixel `(color, z)` in registers across consecutive draws targeting the same `(FBP, ZBP)`; keep workgroup shared memory `≤ 4 KiB` for high occupancy across all mobile and desktop GPUs.

**Exit Gate:** `≥ 99.5%` of GS draws and uploads across all 8 retail scenes execute on GPU compute with `0` mid-field CPU `checkpoint_software()` double-draw replays, validated against `gs::Reference` across Vulkan and Metal.
- *Status (2026-12-25):* built as described, with these differences. A pass is limited to `4,096` records and a batch to `64` passes; a full batch goes to the device at once. The host sends IMAGE words as they arrive, and the upload kernel computes their addresses. An upload into a texture of the open pass does not end it, because earlier draws sample a saved copy of the page. `LOCAL -> LOCAL` blits were deprioritized after 40-field profiling across all 8 retail titles recorded `0` target-overlapping transfers. Retail 8-game verification and paired timing are complete; see the Step 1 and Step 2 status in [Section 5](#5-detailed-end-to-end-next-steps-from-current-checkpoint-to-mid-tier-mobile-60-fps).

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
   - *Status (2026-12-22):* busy phases now run through one exact bus loop with VU1 leading up to its next kick; quiet phases extend over an IOP lead of up to 128 ticks by default with an undo log (`iop_lead.rs`, `Iop::quiet_ticks` replaces `can_defer`). Grouped runs match `OBELISK_PS2_LOCKSTEP=1` on all eight scenes over 180 fields.
3. **Zero-Clone, PC-Cached `WaitLoop` Active During DMA:**
   - Replace `self.clone()` (`> 1.4 KiB` copy in [`wait.rs`](../crates/cpu-r5900/src/wait.rs)) with a `≤ 128`-byte stack `ProbeDelta` recording up to 4 written GPRs, `HI`/`LO`, and watched addresses against `&self`.
   - Cache verified spin-loop descriptors in a 16-entry direct-mapped table keyed by `(phys_pc, page_generation)` so polling loops on `CHCR.STR`, `GIF_STAT`, `VIF1_STAT`, `GS_CSR`, and kernel semaphores engage on the **first** turn without a 64-attempt delay and survive unrelated DMA RAM writes.

**Exit Gate:** Scheduler turns/field drop below `15,000`, `WaitLoop` skips `> 95%` of spin-wait ticks, and single-step differential boundary checks pass 100%.
- *Status (2026-12-26):* six scenes take `5,800–9,700` turns per field. *Vice City* (`17,900`) and *The Simpsons* (`26,300`) still miss the limit.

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
- *Status (2026-12-26):* built without decoded instructions, see Step 4 in [Section 5](#5-detailed-end-to-end-next-steps-from-current-checkpoint-to-mid-tier-mobile-60-fps). Static tables hold one function per operation, and each function calls the next. Loads and stores find their page in tables of 256 translations. By profile share and field time, an EE instruction now takes `2.8–4.4 ns` of host time instead of `6.4–10.7 ns`, a factor of `2.1–3.1`.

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
- *Status (2026-12-26):* `VU0` and `VU1` run lines of decoded pairs, see Step 3 in [Section 5](#5-detailed-end-to-end-next-steps-from-current-checkpoint-to-mid-tier-mobile-60-fps). AArch64 NEON works in double precision instead of the guarded `float32x4_t` path of item 2, because the reference rounds that way. Bulk unmasked `VIF` `UNPACK` is active. VU work takes `28–43%` of the emulation thread, more than any other part, and is now mostly arithmetic.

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

---

## 5. Detailed End-to-End Next Steps (From Current Checkpoint to Mid-Tier Mobile 60 FPS)

The implementation has completed **Phase 0** (zero-overhead `--features reference` replay harness, `OnceLock` flag caching, macOS headless Metal GS compute + differential shadow verifier), **Phase 1** (`GsBackend` + `GsResidency`, GPU checkpoint resolve retiring CPU double-drawing, demand-only readback), **Phase 2** (`16,384` records / `64` passes, 18-bit signed GS coordinates `[-65535, 65535]`, perspective `STQ` sprites, DDA `LINE`/`LINESTRIP`, tight `Pages::texture_region`, read-only `ZMSK` separation, ordered GPU `HOST -> LOCAL` uploads), and the **exact bus loop + `VU1` lead + `IOP` lead** scheduler architecture. **Steps 1 to 4** are complete and Step 5 is in progress. Their status blocks list what remains.

Execute the remaining end-to-end work in the seven sequential steps below. Do not skip differential verification between steps.

```mermaid
flowchart LR
    S1["Step 1: 8-Game Metal Parity & Post-GPU Attribution"]
    S2["Step 2: Residual GS Fallbacks, Async Kicks & Tile Caching"]
    S3["Step 3: VU1 Lines & Undo Deduplication"]
    S4["Step 4: EE Instruction Chains & Direct Data Pages"]
    S5["Step 5: Scheduler Windows, GS & VU1 Threads, Conditional IPU/SPU2 SIMD"]
    S6["Step 6: 16-Target Build Matrix, Libretro Probes & Vulkan Validation"]
    S7["Step 7: Physical Mid-Tier Android Vulkan & iOS Metal 15-Min Soak"]

    S1 --> S2 --> S3 --> S4 --> S5 --> S6 --> S7
```

---

### Step 1 — 8-Game Hardware GPU Differential Parity & Post-GPU Baseline Attribution
**Goal:** Validate bit-exact / per-pixel parity of the new Phases 1–2 GPU compute pipeline across all 8 archived retail scenes, wire hardware GPU support into the paired benchmark runner, and measure the true post-CPU-rasterization host profile.

1. **Extend [`bench_ps2.py`](../tests/bench-suite/bench_ps2.py) for Hardware GPU Paired Timing:**
   - Currently `bench_ps2.py` (line 13) strips all `OBELISK_PS2_*` environment variables (`env = {k: v for k, v in os.environ.items() if not k.startswith("OBELISK_PS2_")}`), which silently disables `OBELISK_PS2_METAL=1` if passed from the shell.
   - Add two explicit CLI flags to `bench_ps2.py`:
     - `--metal`: sets `env["OBELISK_PS2_METAL"] = "1"` on **both** `baseline` and `candidate` (for comparing two GPU-enabled commits).
     - `--candidate-metal`: sets `env["OBELISK_PS2_METAL"] = "1"` only on `candidate` while leaving `baseline` on software GS (for direct A/B/B/A measurement of hardware GPU compute vs. CPU software rasterization on the exact same binary).
   - Update the stale error string `"build with reference,ps2-debug"` in `bench_ps2.py` (line 26) to `"build with --features reference"`.

2. **Run 8-Game Per-Field GPU-vs-CPU Differential Verification (`OBELISK_PS2_VERIFY_GPU=1`):**
   - Build the release probe without debug overhead:
     ```sh
     cargo build --release --locked --offline -p obelisk-core-psx --features reference --example ps2_bringup
     ```
   - Run 40-field and 180-field shadow comparisons across all 8 retail snapshots (*The Simpsons: Hit & Run*, *Robot Wars*, *GTA: Vice City*, *GTA: San Andreas*, *Dragon Ball Z: Budokai Tenkaichi 3*, *Fullmetal Alchemist 3*, *Tenchu: Wrath of Heaven*, *Naruto Shippuden: Ultimate Ninja 5*):
     ```sh
     OBELISK_PS2_LOAD="<start>:<state_path>" \
     OBELISK_PS2_VERIFY_GPU=1 \
     OBELISK_PS2_BENCH=1 \
     target/release/examples/ps2_bringup <rom0> <disc> <end> - '<buttons>'
     ```
   - **Triage procedure if any pixel diverges at field `F`:**
     1. Re-run stopping at `F` with `OBELISK_PS2_SAVE="F:/tmp/div.state"`, then run single-field `F..F+1` with `--features reference,ps2-debug` and `OBELISK_PS2_DUMP=/tmp/div_dump` to pinpoint the exact primitive record.
     2. Inspect the three highest-risk rounding boundaries first:
        - DDA `LINE`/`LINESTRIP` endpoint and negative-slope tie-breaking in [`ps2_gs_draw.comp`](../crates/gpu-hal/shaders/ps2_gs_draw.comp) vs. [`draw.rs`](../crates/gpu-hal/src/gs/draw.rs).
        - `PSMT8H`/`PSMT4HL`/`PSMT4HH` page maps when interleaved with uploads of the same pass in [`batch.rs`](../crates/gpu-hal/src/gs/batch.rs).
        - `REGION_REPEAT` (`CLAMP` mode 3) mask/offset interactions with tight `Pages::texture_region` bounds.
     3. Add a minimal synthetic regression test to [`gs/tests.rs`](../crates/gpu-hal/src/gs/tests.rs) for every fixed edge case before re-running all 8 games.

3. **Capture Post-GPU Paired Timings & Per-Subsystem Attribution:**
   - Run `bench_ps2.py --candidate-metal --pairs 2 --fields 60` (and full 500/600-field movement sequences) across all 8 scenes to establish hardware GPU field rates (`fields/s`, `p50_ms`, `p95_ms`, `late`) on the reference host.
   - Run a separate `--features reference,ps2-metrics` pass with `OBELISK_PS2_METAL=1` across 40 fields per game and record:
     - Total GS draws deferred to GPU vs. residual CPU `sync_for_cpu` fallbacks (broken down by reason).
     - Mid-field `resolve_gs` calls/field and demanded readback pages/bytes per field.
     - Updated share of host wall time across EE `run_burst`, `lead_vu1`, scheduler/DMAC/VIF, and IOP/SPU2/IPU.

**Step 1 Exit Gate:** All 8 retail scenes pass `OBELISK_PS2_VERIFY_GPU=1` with `0` scanout mismatches; A/B/B/A Metal-vs-software benchmark table and post-GPU subsystem profile are recorded in [`results.md`](results.md) and [`ps2-bench.csv`](ps2-bench.csv).

**Step 1 status (25 December 2026): exit gate met.** All 8 scenes pass `OBELISK_PS2_VERIFY_GPU=1` over 40 and 180 fields. The runs found and fixed an upload ordering race and stale unmirrored pages after an asynchronous submission, and the GPU upload queue now accepts any format and pitch. Metal ran at `36–76%` of the software GS rate over 60 fields, with `99.96%` of in-scissor primitives on the GPU. See [results](results.md#hardware-gs-parity-metal-timing-and-asynchronous-gpu-kicks) for the tables, the subsystem profile and the replay tools (`OBELISK_PS2_GPU_RECORD`, `recorded_case_matches_devices`, `recorded_case_gpu_time`).

---

### Step 2 — Residual GS Fallback Elimination, Async Mid-Field Kicks & Tile Bandwidth Tuning
**Goal:** Push GPU draw/upload residency above `99.5%`, overlap GPU compute execution with mid-field EE/VU geometry generation, and cut swizzled VRAM bandwidth for mobile tile GPUs (`Adreno`, `Mali`, `Apple`).

| Item | Result |
| :--- | :--- |
| 1. Primitives wider than `2,048` pixels | No work needed. No scene rejects one inside the scissor |
| 2. `PRIM.AA1` | [Covered on the device](results.md#aa1-edges-on-the-compute-backend) for eligible lines and triangles. Check fringe texture dependencies and hardware rounding before narrowing the page range |
| 3. Submissions without a wait | Done. A full batch goes to the device while the emulation thread goes on |
| 4. Color and depth in registers | Color is done. Every draw still reads and writes depth in memory; change that only if phones need it |
| 5. Exact interpolation on a fast path | Done |
| 6. Cheap upload queuing | Done. The host stages raw IMAGE words with one descriptor per transfer, and [`ps2_gs_upload.comp`](../crates/gpu-hal/shaders/ps2_gs_upload.comp) computes the addresses |
| 7. A second staging region | Done. A submission waits only for the previous one in its own region |
| 8. GPU paths for the remaining fallbacks | Done, except for one blur per field in *San Andreas* |
| 9. Device time in *The Simpsons*, *Robot Wars* and *Tenchu* | Done. Uploads no longer split passes, and lanes skip primitives that miss them |

**Step 2 Exit Gate:** `≥ 99.5%` of all retail GS records execute on GPU compute; mid-field synchronous GPU waits drop to near-zero on `OnContextDestroy`; 8-game `OBELISK_PS2_VERIFY_GPU=1` remains 100% clean.

**Step 2 status (26 December 2026): exit gate met on Metal.** See [results](results.md#raw-uploads-gpu-fallbacks-two-staging-regions-and-larger-passes) for the measurements and the [technical reference](README.md#ps2-drawing-on-the-gpu) for the design.

- **Residency:** the GPU draws every primitive inside the scissor in seven scenes, over 40 fields each. *San Andreas* leaves one draw per field to the CPU.
- **Waits:** with queued presentation the emulation thread does not wait for the GPU. The readback for the *San Andreas* draw now happens on the `obelisk-gs` thread (Step 5).
- **Parity:** all eight scenes match the software GS over 40 and 180 fields, with `256` and `64` lanes and with assertions and overflow checks enabled.
- **Speed:** the scenes run `4–36%` faster than before this step if the core waits for each picture, and `20–67%` faster with queued presentation.
- **Device time:** GS work takes `6.5–17.0 ms` per field, down from `9.5–37.9 ms`. It fits the field budget in all eight scenes.
- **Workgroup size:** the draw kernel runs `256` lanes where the device allows it and `64` elsewhere, as the revised [Decision 3](#2-locked-architectural-decisions-cross-platform--device-general) permits. It is one kernel with the size as a specialization constant.
- **Vulkan:** both sizes pass the device tests and two captures on three desktop drivers, without a validation message.
- **A race found later:** two draws of one pass could write the same address from different tiles, if one of them went past the width of the buffer. The result then changed from run to run. No scene showed it. Random packets in the tests of Step 5 did, and such a draw now starts a new pass.

Open after this step:

- **Phones:** no phone GPU has run these kernels. Check the first launch as well as the speed. The [current draw kernel](results.md#sharing-the-gs-fragment-shader) has 367,376 bytes of Vulkan SPIR-V. The earlier `2.5 s` Metal measurement used a larger shader.
- **The *San Andreas* blur** samples its own target one pixel away. The software GS shows each pixel the results of the ones before it. Hardware probably samples an older copy from its texture cache. Test that on hardware before changing the reference.
- **Failed submissions:** if the device rejects a command buffer, for example because an iOS app is in the background, the core stops presenting pictures and loses pages that only the device had. Step 7 tests this.

---

### Step 3 — VU1 Lines and Undo Deduplication
**Goal:** Cut the host work around each VU1 instruction pair, with the same results and the same cycle counts.

[Counts from all eight scenes](results.md#vu1-work-per-field) changed this step. Its former target, the scalar fallback, handles at most `1.5%` of VU1 cycles. The cost was in questions that the issue loop asked at every pair, although the answers stay the same as long as the code does: which pair stalls, which flags it sees, whether the divider is done, and which half writes first.

| Item | Result |
| :--- | :--- |
| 1. Decode straight runs of pairs into lines ([`vu/issue.rs`](../crates/cpu-r5900/src/vu/issue.rs)) | Done. A line holds up to 16 pairs and a delay slot. Its operations call each other in turn. Decoding settles the stalls, the flags that each reader sees, the order of the two halves and the branch targets |
| 2. Check the code once per line | Done. A line is compared with the micro memory again only after something could write there |
| 3. Skip empty cycles | Done. Stalls and `NOP` pairs only add to the cycle count |
| 4. Keep the loop for single pairs | Done. It runs where the budget ends inside a line, so a lead can still stop at any cycle |
| 5. Save each quadword once per mark ([`vu.rs`](../crates/cpu-r5900/src/vu.rs)) | Done |
| 6. Decode EFU operations | The [elementary functions](../crates/cpu-r5900/src/vu/efu.rs) execute in the scalar path, including approximate sine, arctangent and exponential. Cached issue, exact rounding and the P pipeline remain open |

**Step 3 Exit Gate:** no scene slower in paired runs; random programs, rewinds and save states match `step_scalar`; all 8 retail games match `OBELISK_PS2_LOCKSTEP=1` over 180 fields. This replaces the former gate, which asked for a `SLOW` rate of zero.

**Step 3 status (26 December 2026): exit gate met.** See [results](results.md#vu1-lines) for the measurements and the [technical reference](README.md#ee-iop-and-vector-execution) for the design.

- **Speed:** the paired runs gained `10.5–25.9%`, most in *Fullmetal Alchemist 3* and *The Simpsons*. The whole process needs `13–25%` fewer host instructions per field.
- **Parity:** all eight scenes match `OBELISK_PS2_LOCKSTEP=1` over 180 fields, and the software GS over 40 fields with `256` and `64` lanes.
- **Tests:** random programs with random budgets leave the same saved state as `step_scalar`, also after rewinds and code changes. All `65` deliberate errors in the new code made a test fail.
- **Flags:** the lines pass raw MAC flags from operation to operation, and `STATUS` is worked out only when a program reads it. This came with Step 4.

Open after this step: the interpreter sets `P` at once, and `WAITP` never waits. On hardware an EFU operation takes many cycles. This step kept that behavior so that before and after stay comparable. Correct it separately, with a test on hardware or against a documented cycle table.

---

### Step 4 — EE Instruction Chains and Direct Data Pages
**Goal:** Remove the checks around each plain EE instruction, with the same results and the same cycle counts.

EE work took `22–49%` of the main thread. [A profile by part](results.md#ee-work-per-field) of four scenes put `34–40%` of that into checks around each instruction: budget, page, word, opcode class and loop detection. Another `20–22%` went into address translation for loads and stores.

The former tasks of this step were measured one by one. A larger translation cache saved `0.2–3.9%` of the host cycles. `LQ`/`SQ` without a bus call and a larger `DecodeCache` made almost no difference. Decoded blocks were tried as well. Chains without any decoded state are simpler and faster.

| Item | Result |
| :--- | :--- |
| 1. Run plain instructions as chains ([`steps.rs`](../crates/cpu-r5900/src/steps.rs)) | Done. Two static tables hold one function per operation. Each one reads the next word from RAM and calls its function last, which compiles to a jump. This replaces the `DecodeCache` |
| 2. Check the budget and the page once | Done. A chain knows where straight code has to stop, and follows branches with their delay slots inside the page |
| 3. Find data pages without a call | Done. Loads and stores have a table of 256 translations each. One comparison covers the page, the address space and the alignment, and a second one the DMA guards |
| 4. Look for loops only behind a backward branch ([`burst.rs`](../crates/cpu-r5900/src/burst.rs)) | Done |
| 5. Give every operation its own function | Done for `COP1`, `MMI`, the VU0 macro operations and the unaligned transfers |

**Step 4 Exit Gate:** paired speedup in the EE-heavy scenes (*The Simpsons*, *Robot Wars*, both *GTA* games) and no slower scene; random programs with random budgets match `Cpu::step`, including code that changes, TLB writes and DMA guards; all 8 retail games match `OBELISK_PS2_LOCKSTEP=1` over 180 fields.

**Step 4 status (26 December 2026): exit gate met.** See [results](results.md#ee-chains-and-longer-windows) for the measurements and the [technical reference](README.md#ee-iop-and-vector-execution) for the design.

- **Speed:** together with the scheduler work of Step 5, the paired runs gained `31–81%`. The host time per EE instruction fell from `6.4–10.7 ns` to `2.8–4.4 ns`.
- **Parity:** all eight scenes match `OBELISK_PS2_LOCKSTEP=1` over 180 fields and the software GS over 40 and 180 fields.
- **No code generation:** the tables are constants of the program, and no guest instruction is kept in decoded form. The [decision against a JIT](#1-overall-architecture--end-to-end-assessment) stands.
- **Other targets:** optimized builds for x86-64 turn the calls into jumps. On 32-bit Arm they nest. A chain therefore ends after 256 instructions, so its stack use is bounded.
- **What is left:** about `45%` of the EE time goes into host jumps that were predicted wrongly.

---

### Step 5 — Post-GPU Scheduler Windowing (`VIF0` / `MFIFO`) & Conditional `IPU` / `SPU2` SIMD
**Goal:** Collapse any remaining active-field or FMV bottlenecks exposed by the Step 1 post-GPU profile so every scene clears the desktop `< 5.5 ms` P95 proxy target before physical mobile testing.

1. **Audit `VIF1` + `lead_vu1` Overlap & Guarded `VIF0` / `MFIFO` Windows ([`ps2/bus.rs`](../crates/obelisk-core-psx/src/ps2/bus.rs), [`dmac.rs`](../crates/obelisk-core-psx/src/ps2/dmac.rs)):**
   - Inspect `grants` bins (`≤2`, `3..=8`, `9..=32`, `>32`) from Step 1's `ps2-metrics` logs on *The Simpsons* and *Robot Wars*.
   - Where `Ch0` (`VIF0`) or `Ch8`/drain `MFIFO` traffic still forces short `tick(1)`/`tick(2)` windows in `Board::burst_window` ([`bus.rs`](../crates/obelisk-core-psx/src/ps2/bus.rs#L186-L271)), add guarded multi-quadword source/ring ranges bounded by:
     - `VIF0`: non-stalling `UNPACK`/`NOP` words up to the next `MSCAL`/`MSCNT`/`FLUSH` or tag `IRQ` while `vu0_window` is updated to the exact launch cycle.
     - `MFIFO`: exact ring byte distance between `Ch8.MADR` and the draining channel's `TADR`/`MADR` so ring-empty `MEIS` fires on the exact bus grant.

2. **Conditional FMV & Audio Kernels (Execute Only Where Post-GPU Profile Shows `> 0.85 ms` Reference / `> 2.2 ms` Mobile-Equivalent Cost):**
   - **AArch64 NEON `IPU` Butterfly IDCT & 16-Pixel YCbCr→RGBA CSC ([`ipu.rs`](../crates/obelisk-core-psx/src/ps2/ipu.rs)):** Vectorize the separable 1D integer butterfly transform (`int16x8_t` / `int32x4_t`) and `Ipu::colour` BT.601 conversion + 4×4 RGB16 dithering on `#[cfg(target_arch = "aarch64")]`, keeping the portable integer butterfly implementation for all other targets and differential tests (targeting *Robot Wars* and *Fullmetal Alchemist 3*).
   - **Wider `IOP` `quiet_ticks` Horizon ([`iop_lead.rs`](../crates/obelisk-core-psx/src/ps2/iop_lead.rs)) & Vectorized `SPU2` Interpolation ([`spu2.rs`](../crates/audio-spu/src/spu2.rs)):** The [lead cap](results.md#longer-iop-windows) is 128 by default and 512 with `ps2-long-windows`, subject to existing device deadlines. If justified by profiling, vectorize 4-tap Gaussian voice interpolation + stereo reverb FIR taps on `aarch64`.

**Step 5 Exit Gate:** All 8 retail gameplay replays achieve **`P95 < 5.5 ms` on the reference host with `OBELISK_PS2_METAL=1`** (corresponding to `≤ 14–16 ms` on mid-tier mobile big cores) and `< 1.5 ms` on idle VBlank fields, with 100% parity against `OBELISK_PS2_LOCKSTEP=1`.

The [hardware comparison](results.md#vu1-elementary-function-products) now matches 76 of 78 programs. The elementary function test matches 193 of 208 result lines. Check more ordered products on a console and resolve the reserved control reads and EFU differences against hardware. Keep the timing model fixed when comparing execution strategies. The EFU writes P immediately, so programs that read P early still need separate testing.

**Step 5 status (28 December 2026): in progress, exit gate not met.** The scheduler part went first, because short grants were the largest cost outside the processors. The number of grants per field fell by `8–78%`, and by more than half in five scenes. See the results for the [windows](results.md#ee-chains-and-longer-windows) and for the [GS thread](results.md#gs-front-end-on-its-own-thread).

| Item | Result |
| :--- | :--- |
| VU multiplication | [Shared multipliers](results.md#shared-multipliers-in-the-vector-units) remove one widening conversion per ARM64 broadcast product. Measure the effect on field delivery with the same graphics backend |
| Short VU grants | [Known groups that cannot fit](results.md#vector-instructions-near-the-end-of-a-grant) fall back to the existing single-pair path before flag setup. Oversized budgets no longer skip the end pair. Compare on ARM64 |
| Paired VU transfers | [Two adjacent full loads or stores](results.md#paired-vu-memory-transfers) can share one interpreter call. Measure the change with GPU drawing |
| Portable VU arithmetic | [Portable narrowing](results.md#portable-vu-arithmetic) now handles ordinary vector results directly. The ARM64 NEON path also computes underflow with fewer instructions. Measure both changes on hardware |
| Masked VU0 stops | [INTC_STAT polling](results.md#polling-masked-vector-interrupts) now observes the stop on its issue cycle. Compare loop counts on hardware |
| VU0 inside bursts | Done. A burst brings VU0 up to the current tick, starts programs in it and waits for them. It leaves the burst only while `VIF0` is active or `INT_VU0` is enabled |
| `COP0`, traps and interrupts inside bursts | Done with a guest kernel. The clock of `COP0` catches up before each instruction that uses it |
| IOP lead | Done. It runs up to the next device access, through interrupt handlers and while the drive looks for a sector. The [12-field traces](results.md#longer-iop-windows) found room for a longer lead in every scene. Keep the 512-tick experiment opt-in until a GPU-backed comparison shows a reproducible improvement |
| `VIF1` interrupts | Done. A window follows the DMA chain and the packet lengths up to the next command that interrupts, instead of stopping `8` ticks after each grant |
| Longer windows | Done. The limit doubles from `256` to `1,024` ticks while the EE uses all of it |
| Display reads | [Packed 16-bit scanout](results.md#packed-display-reads) preserves distinct source rows and folds identical display circuits. Measure GPU time, queue stalls and actual completed fields on hardware. |
| GS front end on its own thread | Done. The emulation thread passes raw GIF packets on. The `obelisk-gs` thread decodes them, builds the batches and submits them, also with a GPU backend. The paired runs gained `9–30%`. This revises [Decision 1](#2-locked-architectural-decisions-cross-platform--device-general) |
| A lead that follows a yield | Fixed. When a PATH1 read forces VU1 to rewind, `run_units` ends the group. VIF1 commits its writes before VU1 can see a new window. The regression test reads 42 in both modes. It read zero with the old grouped path |
| Checks previously covered only by random programs | Each now has a directed test. They cover a changed DMA tag, a changed DMA payload, an EE page boundary and a late flag read through a primed VU cache. Removing each guard failed its test |
| First-cycle PATH1 reads | [Measured](results.md#first-cycle-path1-reads). At the start of a VU1 window the logged quadword is the input for a simultaneous graphics read. Keep the rewind for any later overlap, including a second quadword in the same call |
| VU1 leads that are taken back | VIF1 tests ready input and fill rows, skipping holes left by STCYCL. A conflict limits later speculation at the same instruction while channel 1 is armed. [Recovery](results.md#recovering-after-upload-conflicts) adds 32 cycles to the limit per full window. A separate [first-cycle PATH1 read](results.md#first-cycle-path1-reads) uses the original quadword. Confirm the net cost with GPU delivery |
| VU1 on its own thread | [Experimental](results.md#vu1-worker). The probe can follow VIF1 transfers and run private copies through consecutive kicks. The live board checks each result and falls back without waiting. The [alternating software runs](results.md#alternating-worker-measurements) showed no reliable speedup. Keep it opt-in. Measure snapshot cost and late results with GPU rendering. The [earlier simulation](results.md#a-thread-for-vu1-simulated) estimated an upper bound, not a measured gain |
| `DMAC` and `INTC` register writes | Partial. [D_STAT acknowledgements](results.md#dma-completion-acknowledgements) can stay in an EE burst for idle channels if the flag is masked or already clear. Pending enabled flags, mask changes and mixed writes still synchronize. With either IOP limit, [idle setup](results.md#idle-dma-setup-with-the-standard-iop-limit) includes channel control with STR clear, scratchpad addresses and the producer address outside ring mode. D_PCR writes can retire in a burst when priority stays disabled. [A priority change](results.md#dma-priority-and-chain-tags) from a chain tag limits the window. STR, live channels and the MFIFO producer pointer in ring mode still synchronize. An INTC acknowledgement can retire at the start of a grant if it only clears masked sources. All 13,025 remaining INTC clears in the short runs affected enabled requests. A [synchronized store](results.md#interior-dma-grants-and-synchronized-stores) can retire alone at a grant boundary without another decode |
| Interior `UNPACK` transfers | [Masks and packed triples](results.md#masked-and-three-component-vif-transfers) now use complete quadwords. The share of words decoded this way rose from 61.7% to 92.7% over the eight replays. [Narrow vectors and STMOD](results.md#vif-row-arithmetic-and-narrow-vectors) raised this to 94.2%. [Aligned ends](results.md#aligned-vif-packet-ends) raised the share to 96.5%. Lockstep now decodes even a single grant word by word. The [isolated decoder](results.md#timing-the-last-quadword-separately) saved an estimated 0.006–0.236 ms per field for final packets outside the row copy. Keep IRQ and launch boundaries exact |
| Guarded `VIF0` / `MFIFO` windows | [MFIFO range guards](results.md#mfifo-address-boundaries) now follow holes and forced bits in ring addresses. [VIF0 and PATH3](results.md#interior-dma-grants-and-synchronized-stores) can group interior payloads up to the next observable event. Measure game delivery separately |
| `IPU` and `SPU2` kernels | Not needed so far. The IOP and `SPU2` take at most `2.3%` of the emulation thread |

**What this step can reach.** The gate asks for a P95 below `5.5 ms`. It is `14.4–35.4 ms` now, so that takes another factor of `2.6–6.4`. The rest of this step does not add up to that: a VU1 thread may bring `8–42%`, and the other open items a few percent each.

If a phone core does `0.35–0.42` times the work of a reference core, an average field takes `82–98 ms` in *The Simpsons*, `46–56 ms` in *Robot Wars* and `25–42 ms` in the other scenes, against `16.7` or `20 ms`. This is an estimate. No phone was measured.

**A decision for the owner.** Mid-tier phones need a change to one of three things: the [decision against generated code](#1-overall-architecture--end-to-end-assessment), the exact timing, or the target. Generated code alone may not be enough. In *The Simpsons*, about `30%` of the emulation thread goes into the scheduler, the DMA channels, `VIF1`, the GIF and the EE bus. That is the price of exact timing.

---

### Step 6 — Cross-Target Build Matrix, Libretro C Harness & Vulkan Dual-Residency Validation
**Goal:** Prove full portability, zero undefined/unvalidated GPU behavior, and complete PS1 + PS2 conformance across all 16 supported compilation targets before physical device deployment.

1. **Host Conformance & Release Libretro C Probes:**
   ```sh
   CARGO_NET_OFFLINE=true ./scripts/build.sh check
   ```
   - Must pass rustfmt, Clippy (`-D warnings` across default, `--no-default-features`, and `--all-features`), all workspace Rust unit/integration suites, and `check_core.py` C Libretro probes (PS1 + PS2 rendering, stereo PCM, DualShock rumble, VFS reentrant reset, memory card persistence, and `OBLKPS1`/`OBLKPS2` save-state validation).

2. **16-Target Cross-Compilation & Packaging Check:**
   ```sh
   ./scripts/build.sh cross
   ./scripts/build.sh package macos ios ios-simulator android
   ```
   - Verify 16 KiB ELF load-segment alignment on all 4 Android ABIs (`arm64-v8a`, `armeabi-v7a`, `x86_64`, `x86`), verify `macos/obelisk_psx_libretro.dylib` links **zero** `Metal.framework` symbols in default builds, and verify all 25 exported Libretro ABI entry points.

3. **Vulkan Khronos Validation & Context-Loss Recovery (`OnContextDestroy` + `BeforeFrontend`):**
   - Run `./scripts/build.sh vulkan` (and Android emulator `arm64-v8a` `./scripts/build.sh android`) with `VK_LAYER_KHRONOS_validation` enabled:
     - **Case A (`GsResidency::OnContextDestroy`):** Trigger `before_vulkan_destroy` mid-gameplay after multi-pass 3D draws and GPU `HOST -> LOCAL` uploads, destroy and recreate the `VkDevice`/swapchain, and assert byte-identical post-recreate VRAM and scanout frames.
     - **Case B (`GsResidency::BeforeFrontend`):** Simulate an unannounced frontend context reset between `retro_run` calls without `before_vulkan_destroy`, verifying that CPU VRAM + the retained `Batch` reconstructs the exact frame with zero missing geometry or validation errors.

4. **Full 4,300-Field 8-Game Replay Sign-Off:**
   - Execute the complete 10-second guest movement schedules (`600` NTSC / `500` PAL fields per title = `4,300` fields, `3,138` distinct pictures, `3,841,440` stereo frames) comparing Metal GPU execution against the scalar reference end-to-end, confirming byte-identical final `.state` files and `0` warm-loop core heap allocations.

**Step 6 Exit Gate:** `0` warnings, `0` Vulkan validation messages, `16/16` targets green, and `8/8` full-length gameplay end states matching byte-for-byte.

---

### Step 7 — Physical Mid-Tier Mobile Qualification (Android Vulkan & iOS Metal)
**Goal:** Qualify sustained native cadence (`59.94 fields/s` NTSC / `50.00 fields/s` PAL), audio stability, memory footprint, and thermal steady-state inside RetroPal / Yage on physical mid-tier phones.

1. **Physical Device Qualification Matrix:**
   | Tier & Backend | Representative Hardware | Primary Risks Validated |
   | :--- | :--- | :--- |
   | **Android Mid-Tier Adreno (Vulkan v5)** | Snapdragon 7-series / 865–7+ Gen (`Adreno 640–725`) | Tile-binning compute occupancy, `OnContextDestroy` zero-copy residency, sustained 3 W CPU+GPU governor scaling |
   | **Android Mid-Tier Mali / Xclipse (Vulkan v5)** | Dimensity 8000 / Tensor / Exynos (`Mali-G610 / G78 / G710`) | `HOST_CACHED` `GsReadback` coherency & `vkInvalidateMappedMemoryRanges`, storage-buffer masked writes, barrier latency |
   | **iOS Mid-Generation Apple GPU (Metal V2 & V1)** | iPhone 11–13 (`A13–A15`) | RetroPal `Metal V2` queued overlap, shared-buffer coherency, `< 250 MB` iOS Jetsam RSS ceiling |

2. **15-Minute Thermal Steady-State Soak Protocol (Per Device Family):**
   - Enable `obelisk_ps1_trace = enabled` to log 120-field `idle_active_n_p50_p95_p99_us` telemetry windows with negligible overhead.
   - Run 15 minutes of continuous active gameplay on the heaviest full-rate NTSC/PAL scenes (*The Simpsons: Hit & Run*, *Robot Wars*, *GTA: San Andreas*, *Tenchu*) unplugged on battery at normal screen brightness:
     - **Field Pacing:** NTSC sustained `59.94 fields/s` (`P95 ≤ 16.0 ms`, `P99 ≤ 17.5 ms`); PAL sustained `50.00 fields/s` (`P95 ≤ 19.0 ms`, `P99 ≤ 20.5 ms`).
     - **Audio:** `0` sustained `48 kHz` SPU2 buffer underruns or crackles after minute 10 (post-thermal-saturation).
     - **Memory:** Peak application RSS `< 250 MB`; `0` warm heap allocations.

3. **Mobile Lifecycle Torture Checklist:**
   - Lock/unlock screen and background/foreground the app 10 times during heavy 3D rendering + FMV playback (exercising Android `VkSurfaceKHR` teardown/recreate and iOS Metal background submission rules).
   - Capture and restore `OBLKPS2` save states mid-draw, verify in-game `8 MiB` memory card saves persist across session restart, test DualShock controller rumble, and test `.m3u` multi-disc tray swap.

**Final Rollout Gate:** All acceptance criteria in [Section 3](#target-acceptance-criteria-all-devices-mid-tier-mobile-baseline) met on physical Android Adreno, Android Mali, and iOS Metal hardware with zero correctness regressions across the 8-game qualification suite.
