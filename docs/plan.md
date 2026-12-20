# PS2 Emulation and PS1 Reuse Plan

## 1. Purpose and Architectural Constraints

Obelisk implements PlayStation emulation inside one unified Libretro shared library (`obelisk_psx_libretro`) built around shared hardware models, portable CPU interpreters, and GPU-accelerated compute rendering over resident guest VRAM.

This document specifies the end-to-end architecture and phased implementation plan for PlayStation 2 (PS2) execution inside the existing workspace while maximizing reuse of the PlayStation (PS1) crates, devices, media stack, frontend session lifecycle, state serializer, and Vulkan/Metal graphics backend.

### 1.1 Non-Negotiable Invariants

1. **Single Libretro ABI Surface**: [crates/obelisk-core-psx/src/lib.rs](../crates/obelisk-core-psx/src/lib.rs) remains the sole `cdylib`/`staticlib` entry point exporting the exact 25 standard `retro_*` C symbols verified by [scripts/build.sh](../scripts/build.sh). No Rust allocation crosses the C boundary with ownership attached.
2. **Strictly JIT-less Execution**: All processors (`R5900`, `R3000A` IOP, `VU0`, `VU1`) execute without runtime code generation or `WX` executable pages. Performance comes from event-bounded direct-memory bursts, proven polling-loop skippers, host SIMD (`NEON` on `aarch64`, `SSE2` on `x86_64`), and GPU compute shaders—preserving full portability across iOS App Store builds (RetroPal Metal V1/V2), Android 16 KiB-page targets, macOS, Linux, and Windows.
3. **Reference Oracles Before Fast Paths**: Every new processor and rasterizer implements a deterministic, `#![no_std]`-clean scalar reference path first (`cpu_r5900::Cpu::step`, `VuCore::step_scalar`, `gpu_hal::gs::Reference`). Burst interpreters, SIMD vector paths, and Vulkan/Metal compute kernels are validated continuously via differential tests against those scalar oracles.
4. **Zero Warm-Frame Allocations**: All guest memories (`PageRam<SIZE>`), FIFO queues, DMA/VIF/GIF scratch buffers, and 8-slot GPU submission rings are allocated once during `retro_load_game` or graphics context reset. `retro_run` performs zero core-owned heap allocations in steady state.
5. **Strict Machine Isolation Over Shared Infrastructure**: PS1 (`33.8688 MHz`, `44.1 kHz` audio, `2 MiB` RAM, `128 KiB` card, `4 MiB` save state) and PS2 (`294.912 MHz` EE / `36.864 MHz` IOP, `48.0 kHz` audio, `32 MiB` EE RAM, `8 MiB` card, `48 MiB` save state) share code and frontend plumbing, never mutable globals or cross-machine timing compromises.
6. **Redistributable Verification Only**: Every phase is gated by synthetic unit tests, differential equivalence suites, and standalone C ABI probes compiled and executed by `./scripts/build.sh check`—never copyrighted retail dumps, proprietary BIOS binaries, or captured retail save states.

### 1.2 Target Acceptance Criteria

| Dimension | Target / Criterion |
| --- | --- |
| NTSC Cadence | Sustained negotiated field rate (`~59.94 fields/s`), `P95 <= 16.0 ms` on target mid-tier ARM64 devices |
| PAL Cadence | Sustained `50.00 fields/s` cadence (`P95 <= 19.0 ms`) |
| Audio | Deterministic `48,000 Hz` stereo PCM from dual-core `SPU2` (`768` IOP clocks/sample), zero sustained underruns |
| Memory Footprint | `~72 MiB` steady-state core allocations; `< 250 MiB` total application RSS including frontend & drivers |
| Warm Heap Activity | `0` core-owned Rust heap allocations per `retro_run` field |
| Save States | Fixed `48 MiB` (`OBLKPS2\0`) envelope, CRC-32 + 52-byte machine/disc/port identity check, atomic rollback on corrupt input |
| PS1 Regression Policy | Zero behavioral, timing, rendering, save-state (`OBLKPS1\0`), or performance regressions on existing PS1 suites |

---

## 2. Repository Audit and PS1-to-PS2 Reuse Inventory

### 2.1 Existing PS2 Groundwork Already in the Workspace

Auditing the seven workspace crates in [Cargo.toml](../Cargo.toml) establishes several live PS2 foundations:

- **Disc, DVD CHD, and ELF Detection ([crates/obelisk-media](../crates/obelisk-media/src/lib.rs))**:
  - [chd_image.rs](../crates/obelisk-media/src/chd_image.rs) already parses MAME CHD v5 `DVD ` metadata tags (`2,048`-byte DVD sector units alongside `2,352`/`2,448`-byte CD units) with bounded 2-hunk caching.
  - [iso.rs](../crates/obelisk-media/src/iso.rs) parses ISO 9660 primary volume descriptors across `> 4 GiB` sparse DVD images, parses `SYSTEM.CNF` `BOOT2 = cdrom0:\...`, extracts product-code territory prefixes (`SLUS`/`SCUS`, `SLES`/`SCES`, `SLPS`/`SLPM`/`SCPS`), and validates 32-bit little-endian MIPS `ET_EXEC` (`e_machine == 8`) ELF headers, program headers, section headers, and `PT_LOAD` bounds (`Reader::elf`).
- **Decoupled PS1-Mode IOP Peripheral Bank ([crates/obelisk-core-psx/src/ps2/mod.rs](../crates/obelisk-core-psx/src/ps2/mod.rs), [devices/iop.rs](../crates/obelisk-core-psx/src/devices/iop.rs))**:
  - `ps2` already re-exports `IopDevices as Ps1ModeIo` and `Tray`. `IopDevices` encapsulates the R3000A I/O peripheral aperture (`0x1f80_1040..0x1f80_1fff`) independently of the board's RAM size and graphics DMA port.
- **Graphics Backend Seams ([crates/gpu-hal](../crates/gpu-hal/src/lib.rs), [negotiation.rs](../crates/obelisk-core-psx/src/negotiation.rs))**:
  - [vulkan/mod.rs](../crates/gpu-hal/src/vulkan/mod.rs) separates shared Vulkan dispatch, 8-slot sync-index mapping (`slot_index`), `image.rs`, and `pipeline.rs` from `vulkan/ps1.rs`.
  - [shaders/compile.py](../crates/gpu-hal/shaders/compile.py) compiles GLSL to Vulkan 1.1 SPIR-V (`glslc` + `spirv-val`), enforces `< 64 KiB` static SSBO member offsets via `spirv-cross --reflect` (protecting mobile Adreno drivers), and emits Metal 2.1/2.2 MSL for iOS RetroPal Metal V1/V2.
  - [negotiation.rs](../crates/obelisk-core-psx/src/negotiation.rs) already negotiates Vulkan 1.1+ with `VK_KHR_dynamic_rendering` and `VK_KHR_dynamic_rendering_local_read`.

### 2.2 PS1-Hardcoded Seams Requiring Phase 0 Generalization

| File | Current PS1 Assumption | Required Generalization |
| --- | --- | --- |
| [crates/obelisk-core-psx/src/lib.rs](../crates/obelisk-core-psx/src/lib.rs) | `Runtime.ps1: Option<Arc<playstation::Session>>` | Rename to `session: Option<Arc<playstation::Session>>` wrapping `GuestMachine::{Ps1, Ps2}`. |
| [crates/obelisk-core-psx/src/lib.rs](../crates/obelisk-core-psx/src/lib.rs) | `valid_extensions: c"exe\|cue\|chd\|iso\|bin\|m3u"` | Extend to `c"exe\|elf\|cue\|chd\|iso\|bin\|m3u"` so standalone redistributable PS2 `.elf` binaries load directly without firmware. |
| [crates/obelisk-core-psx/src/lib.rs](../crates/obelisk-core-psx/src/lib.rs) | `playstation::state::SIZE` (`4 MiB`), `ps1::RAM_SIZE` (`2 MiB`), `ps1::CARD_SIZE` (`128 KiB`) | Query active `Session`: return `(4 MiB, 2 MiB, 128 KiB)` for PS1 and `(48 MiB, 32 MiB, 8 MiB)` for PS2 (`0` when unloaded). |
| [crates/obelisk-core-psx/src/playstation.rs](../crates/obelisk-core-psx/src/playstation.rs) | `av_info()` hardcodes `ps1::AUDIO_HZ` (`44,100`) and `ps1::MAX_HEIGHT` (`512`) | Query machine's `audio_hz()` (`44,100` vs `48,000`), `max_geometry()` (`1024×512` vs `1280×1024`), and `MAX_AUDIO_FRAMES` (`1,024` frames covers PAL `48,000 / 50 = 960` + jitter). |
| [crates/obelisk-core-psx/src/playstation.rs](../crates/obelisk-core-psx/src/playstation.rs) | `Session::run` disc loop reads raw `2,352`-byte CD sectors into `io.cdrom` | Generalize pending disc request enum to `DiscRequest::Cd2352(u32)` (PS1 CD / PS2 CDDA-mode) and `DiscRequest::User2048(u32)` (PS2 `CDVD` ISO/DVD sectors). |
| [crates/obelisk-core-psx/src/playstation.rs](../crates/obelisk-core-psx/src/playstation.rs) | `record.console == Console::Ps2` returns `Candidate::Ps2` and posts `DISC_STATUS` | Route `Console::Ps2` discs to `ps2::Machine::boot` (with `ps2::firmware::lookup`) and `Content::Ps2Elf` to `ps2::Machine::load_elf`. |
| [crates/obelisk-core-psx/src/playstation/disks.rs](../crates/obelisk-core-psx/src/playstation/disks.rs) | `verify()` rejects `Console::Ps2` and enforces CD 100-minute BCD leadout (`< 449,850` sectors) | Parameterize `Disks` by `Console`: enforce 100-minute BCD + sector-4 license on `Console::Ps1`; permit full single/dual-layer DVD leadouts (`> 4,000,000` sectors) on `Console::Ps2`. |
| [crates/obelisk-media/src/iso.rs](../crates/obelisk-media/src/iso.rs) | `Console::Ps2 => { reader.elf(executable)?; None }` discards `product_region` | Return `product_region` (`Region::from_boot_name`) so `ps2::firmware::lookup` matches `SLUS`/`SCUS`, `SLES`/`SCES`, and `SLPS`/`SLPM`/`SCPS` discs automatically. |

### 2.3 Comprehensive Component Reuse Matrix

| Layer / Hardware Block | Reuse Level | Concrete Sharing Strategy |
| --- | --- | --- |
| **Libretro ABI & VFS (`obelisk-abi`, `vfs.rs`)** | **100% Verbatim** | Unchanged C structs, `FrontendVfs` v1/v3 seekable handles, Vulkan v5 + Controlled Destroy + Context Negotiation v1/v2, RetroPal Metal V1/V2, Rumble, Memory Maps, Disk Control. |
| **Page Memory & State (`emu-common`)** | **100% Verbatim** | `PageRam<SIZE>` backs EE RAM (`32 MiB`), IOP RAM (`2 MiB`), GS VRAM (`4 MiB`), SPU2 RAM (`2 MiB`), `ROM0` (`4 MiB`), and `MC2` (`8 MiB`). `Stream`, `State`, `state_fields!`, `state_enum!`, and `sha1` serialize all PS2 state deterministically. |
| **Session Concurrency & Lifecycle (`playstation.rs`, `state.rs`)** | **~95% Shared** | `Session` owns atomic `running` + `generation` cancellation, lock-free input polling, drop-lock reentrant VFS disc reads, AV/geometry announcements, rumble diffing, Vulkan/Metal `checkpoint_vram()`, and CRC-32 save-state rollback for both consoles. |
| **Optical Media & Boot Parsing (`obelisk-media`)** | **~95% Shared** | Reuses `.iso`, `.bin`/`.cue`, `.chd` (CD + DVD v5), `.m3u`, ISO 9660 directory traversal, `SYSTEM.CNF` `BOOT`/`BOOT2`, and `Reader::elf`; adds `Content::Ps2Elf` and `ElfSegment` extraction. |
| **IOP CPU (`crates/cpu-r3000a`)** | **100% Verbatim** | The PS2 IOP is an R3000A (`PRId = 0x0000_001f`) clocked at `36.864 MHz` (`1/8` of EE). Reuses scalar `step()`, `PlainMemory` direct-slice bursts, `Pipeline`, `BurstAccess`, `counted_loop`, and `read_only_period` untouched with `cop2 = None`. |
| **Audio DSP (`crates/audio-spu` -> `SPU2`)** | **~90% Shared DSP** | PS2 `SPU2` is **two PS1 24-voice SPU cores** sharing `2 MiB` (`1,048,576` halfwords) of Sound RAM at `48 kHz`. Because `36,864,000 Hz / 48,000 Hz = 768` IOP ticks/sample, **`SAMPLE_TICKS = 768` is identical to PS1 (`33,868,800 / 44,100 = 768`)**! Extract `SpuCore` over `&mut [u16]`, sharing `AdpcmFilter`, `Voice`, `EnvelopeClock`, `gaussian`, noise, and `Reverb` across `Spu` (1 core, `512 KiB`) and `Spu2` (2 cores, `2 MiB`). |
| **Timer Horizon Math (`devices/timers.rs`)** | **~85% Shared** | Closed-form `Series` wrapping/periodic hit and horizon math drives PS1 Timers 0–2, PS2 IOP Timers 0–5 (16-bit T0–T2 + 32-bit T3–T5), and PS2 EE Timers 0–3 (16-bit `BusClk` `/1`, `/16`, `/256`, `HBlank`). |
| **IOP Interrupts & DMA (`devices/irq.rs`, `dma.rs`, `iop.rs`)** | **~80% Shared** | Generalize `Interrupts` from 11-bit `u16` to 26-bit `u32` + `I_CTRL` master enable (`0x1f80_1078`). Extend `Dma` from 7 channels (`DPCR`/`DICR`) to 13 IOP channels (`DPCR2`/`DICR2` at `0x1f80_1570`, adding `SPU2` Core 1, `DEV9`, `SIF0`, `SIF1`, `SIO2in`, `SIO2out`). |
| **Controllers & Rumble (`devices/sio/pad.rs`, `input.rs`)** | **~90% Shared** | PS2 `SIO2` encapsulates standard PS1 serial pad byte frames inside descriptor FIFOs. Reuse `Pad` (`0x42..0x4D` config + dual-motor `Rumble`) directly and add DualShock 2 commands (`0x41` capability mask, `0x4F` pressure config, 12 pressure bytes). |
| **Video IDCT & CSC (`devices/mdec/transform.rs`)** | **Shared Math** | Reuse fixed-point 1D/2D IDCT and YCbCr-to-RGB clamping/dithering primitives inside EE's `IPU` MPEG-2 macroblock decoder. |
| **GPU Build, Residency & Scanout (`crates/gpu-hal`)** | **~75% Shared Plumbing** | Reuses `compile.py`, `vulkan::{borrow_dispatch, slot_index, image, pipeline}`, `playstation_vulkan`, Metal `Presenter` V1/V2, 8-slot fence/command coalescing, retired-slot suffix upload packing, dirty-tile residency bitmaps, and `Filter` scanout presentation. |
| **EE CPU (`cpu-r5900`), `VU0`/`VU1`, `DMAC`/`VIF`/`GIF`, `GS`, `SIF`, `CDVD`** | **New (PS1 Blueprint)** | Net-new PS2 hardware blocks built strictly with Obelisk's `#![no_std]` reference-oracle + burst/compute patterns. |

---

## 3. Target Workspace and Module Topology

```text
crates/
├── obelisk-abi/                 # Unchanged: C ABI, VFS, Vulkan v5, Metal V1/V2
├── emu-common/                  # Unchanged: PageRam<N>, Stream/State macros, SHA-1
├── obelisk-media/               # Extended: Content::Ps2Elf, ElfImage loader, PS2 region retention
├── cpu-r3000a/                  # Unchanged (#![no_std]): PS1 CPU + PS2 IOP CPU (36.864 MHz)
├── cpu-r5900/                   # NEW (#![no_std]): EE R5900 + COP0 TLB + ps2_f32 COP1 + VuCore (VU0/VU1)
│   └── src/
│       ├── lib.rs               # EeBus, PlainEeMemory, Cpu state, Step, BurstStats
│       ├── float.rs             # ps2_f32 non-IEEE scalar + NEON/SSE2 f32x4 saturating helpers
│       ├── cop0.rs              # Status (EIE/EDI/EXL/ERL), Cause, Count/Compare, 48-entry TLB, SPRAM
│       ├── cop1.rs              # FPU (FPR0..31, ACC, FCSR, MADD/MSUB/RSQRT)
│       ├── execute.rs           # Scalar oracle: MIPS III 64-bit, R5900 MULT1/DIV1, LQ/SQ, MMI0..3
│       ├── memory.rs            # BurstAccess flat page-class lookup, run_plain_until_scalar
│       ├── loop_skip.rs         # 64-bit read_only_period and counted_loop idle skippers
│       └── vu/                  # Const-generic VuCore<CODE_BYTES, DATA_BYTES>
│           ├── mod.rs           # Vu0 (4K/4K, COP2 macro + micro) & Vu1 (16K/16K, micro + XGKICK)
│           ├── upper.rs         # FMAC/FDIV/EFU 4-lane vector ops, MAC/status/CLIP pipelines
│           └── lower.rs         # VI00..15 integer ops, LQ/SQ/ILW/ISW, R LFSR, branches, XGKICK
├── audio-spu/                   # Extended: shared SpuCore over &mut [u16] -> Spu (PS1) + Spu2 (PS2)
├── gpu-hal/                     # Extended: pub mod gs + Vulkan/Metal PS2 GS compute & CRTC scanout
│   ├── shaders/
│   │   ├── compile.py           # Compiles both ps1_* and ps2_gs_* kernels (SPIR-V + MSL + <64K check)
│   │   ├── ps1_raster.comp      # Unchanged
│   │   ├── ps1_scanout.comp     # Unchanged
│   │   ├── ps2_gs_swizzle.glsl  # Shared PSM page/block/column/pixel address math
│   │   ├── ps2_gs_transfer.comp # HOST->LOCAL swizzled upload & LOCAL->LOCAL blit
│   │   ├── ps2_gs_bin.comp      # 16x16 tile primitive binner
│   │   ├── ps2_gs_draw.comp     # Ordered per-tile compute rasterizer (TEX/CLUT/TEST/DATE/ALPHA)
│   │   └── ps2_gs_scanout.comp  # CRTC DISPLAY1+DISPLAY2 PMODE merge + interlace + Filter
│   └── src/
│       ├── raster.rs            # Unchanged PS1 rasterizer & Batch
│       ├── gs/                  # NEW: PS2 GS model, GsBatch, swizzle, Reference oracle, GsPageTiles
│       ├── vulkan/
│       │   ├── mod.rs           # Shared dispatch & 8-slot ring
│       │   ├── ps1.rs           # Unchanged PS1 Vulkan renderer
│       │   └── ps2.rs           # NEW: PS2 GS Vulkan compute + CRTC scanout renderer
│       └── metal/               # Extended: PS1 + PS2 Metal compute & scanout encoders
└── obelisk-core-psx/
    └── src/
        ├── lib.rs               # Unified 25 retro_* entry points dispatching through Session
        ├── playstation.rs       # Generalized Session over GuestMachine::{Ps1, Ps2}
        ├── playstation/
        │   ├── disks.rs         # Console-aware CD + DVD tray/playlist manager
        │   ├── state.rs         # OBLKPS1\0 (4 MiB) and OBLKPS2\0 (48 MiB) envelopes
        │   └── trace.rs         # Per-field diagnostic counters for PS1 & PS2
        ├── devices/             # Shared IOP devices, generalized Timers, Interrupts, DMA, Pad, IDCT
        ├── ps1/                 # Unchanged PS1 board, bus, GTE, EXE loader, SCPH-550x firmware
        └── ps2/                 # NEW: Complete PS2 board
            ├── mod.rs           # ps2::Machine, Boot::{Elf, Firmware}, Picture, Halt
            ├── firmware.rs      # 4 MiB ROM0 loader & ROMVER parser
            ├── hle_elf.rs       # Minimal kernel syscall stubs for firmware-free direct .elf boot
            ├── scheduler.rs     # 294.912 MHz EE / 36.864 MHz IOP slack-window event scheduler
            ├── ee_bus.rs        # EE physical/virtual bus, 32 MiB RAM, 16 KiB SPRAM, INTC, EE Timers
            ├── iop_bus.rs       # IOP 2 MiB RAM, ROM0 mirror, extended IopDevices, SPU2, SIF, CDVD, SIO2
            ├── dmac.rs          # 10-channel 128-bit EE DMAC (Normal/Slice/Chain/MFIFO/Stall)
            ├── vif.rs           # VifCore<IS_VIF1> (UNPACK, STCYCL, STMOD, MPG, MSCAL, DIRECT)
            ├── gif.rs           # PATH1/PATH2/PATH3 arbiter & GIFtag unpacker -> GsBatch
            ├── ipu.rs           # MPEG-2 macroblock VLC + reused fixed-point IDCT/CSC
            ├── sif.rs           # EE<->IOP SBUS mailbox, SIF0/SIF1 128-bit FIFOs, IOP reset handshake
            ├── cdvd.rs          # N/S command controller, deterministic RTC, NVRAM, DVD/CD sector DMA
            ├── sio2.rs          # 16-slot SEND3 packet controller routing to reused Pad + Mc2
            └── mc2.rs           # Formatted 8 MiB PS2 MagicGate memory card + spare ECC
```

### 3.1 Unified `GuestMachine` Interface Inside `playstation::Session`

Instead of duplicating `Session`, `Guest.machine` becomes an enum dispatching across console boundaries while keeping all threading, VFS lock-dropping, rumble diffing, and context-destroy checkpoints single-sourced:

```rust
pub(crate) enum DiscRequest {
    Cd2352(u32),
    User2048(u32),
}

pub(crate) enum GuestMachine {
    Ps1(Box<crate::ps1::Machine>),
    Ps2(Box<crate::ps2::Machine>),
}
```

`GuestMachine` exposes a uniform board surface to `Session`:
- `console(&self) -> Console`
- `audio_hz(&self) -> u32` (`44_100` vs `48_000`)
- `state_envelope(&self) -> (&'static [u8; 8], usize)` (`(b"OBLKPS1\0", 4 << 20)` vs `(b"OBLKPS2\0", 48 << 20)`)
- `ram_region(&mut self) -> (*mut u8, usize)` (`2 MiB` vs `32 MiB`)
- `card_region(&mut self) -> (*mut u8, usize)` (`128 KiB` vs `8 MiB`)
- `memory_descriptors(&mut self) -> ([RetroMemoryDescriptor; 2], usize)` (Main RAM + Scratchpad)
- `begin_field(&mut self) -> Option<u64>`
- `run_until_io_or_field_end(&mut self, left: &mut u64) -> Option<DiscRequest>`
- `supply_disc_sector(&mut self, data: &[u8], ok: bool)`
- `before_disc_io(&mut self) -> bool` and `checkpoint_vram(&mut self) -> bool`
- `drain_audio(&mut self, dst: &mut [[i16; 2]]) -> usize`
- `state(&mut self, stream: &mut emu_common::state::Stream<'_>) -> emu_common::state::Result`

---

## 4. Clock Tree and EE / IOP Slack-Window Co-Scheduler

### 4.1 Exact Integer Clock Hierarchy

All PS2 clocks derive from the Emotion Engine master frequency (`294.912 MHz`) using exact integer ratios—eliminating floating-point drift across multi-hour sessions and save-state boundaries:

| Domain | Frequency | Exact Integer Ratio |
| --- | --- | --- |
| Emotion Engine (`EE`) | `294,912,000 Hz` | `1 EE tick` (master scheduler unit) |
| EE System Bus (`BusClk`) | `147,456,000 Hz` | `2 EE ticks` (`EE / 2`) |
| I/O Processor (`IOP`, PS2 mode) | `36,864,000 Hz` | `8 EE ticks` (`EE / 8`) |
| `SPU2` Sample Frame (`48 kHz`) | `48,000 Hz` | `768 IOP ticks = 6,144 EE ticks` |
| NTSC Scanline (`15,734.2657 Hz`) | `~18,743.3 EE ticks` | Exact rational subtick counter: `294,912,000 × 1,001` |
| NTSC Field (`59.940059 Hz`, `262.5` / `262`/`263` lines) | `4,920,115` / `4,910,736` / `4,929,494` EE ticks | Exact rational field accumulator (same pattern as `ps1::devices::raster`) |
| PAL Field (`50.000000 Hz`, `312.5` / `312`/`313` lines) | `5,898,240` EE ticks mean (`5,888,803` / `5,907,677`) | Exact integer/rational PAL raster counter |

### 4.2 Event-Bounded Slack-Window Execution

Lockstepping `R5900` and `R3000A` every 8 EE cycles would cause >36 million context switches per second and thrash host L1 instruction/data caches. Instead, `ps2::scheduler` applies PS1's event-horizon principle across a bounded synchronization quantum:

```text
FIELD LOOP (remaining_ee_ticks > 0):
  1. Compute ee_quantum = min(
       remaining_ee_ticks,
       MAX_SYNC_SLACK_EE (1,024 EE ticks = 128 IOP ticks ≈ 3.47 µs),
       ee_timers.ticks_to_event(),
       ee_dmac.ticks_to_slice_or_irq(),
       gs_crtc.ticks_to_hblank_or_vblank(),
       vu0_or_vu1.ticks_to_micro_completion()
     )
  2. Run EE CPU burst up to ee_quantum:
     - Fast burst in PlainEeMemory (RAM / SPRAM) + inline VU0 macro ops
     - Step active EE DMAC / VIF / GIF slices interleaved at BusClk granularity
     - EARLY EXIT immediately if EE writes SIF (MSCOM, MSFLG, CTRL, SIF1 DMA start)
       or triggers COP0 EIE/INT0/INT1 state transitions
  3. Advance EE Timers & GS CRTC beam by actual ee_elapsed; latch HBlank / VBlank
     into EE INTC (VBON / VBOFF), GS CSR (HSINT / VSINT), and IOP VBlank edges.
  4. Accumulate iop_credit_ee += ee_elapsed; iop_ticks = (iop_credit_ee / 8) as u32;
     iop_credit_ee %= 8.
  5. While iop_ticks > 0:
     - Compute iop_step = min(iop_ticks, iop_devices.ticks_to_event(), cdvd.ticks_to_event())
     - Run reused cpu_r3000a::Cpu::run_plain_until_scalar(iop_step)
     - Service 13-channel IOP DMAC (SIF0 -> EE Ch5, SIF1 <- EE Ch6, SPU2, CDVD, SIO2)
     - Advance IopDevices (lazy SPU2 queue when idle, Timers 0..5, SIO2, CDVD)
     - If CDVD requires an uncached disc LBA:
         commit clocks -> yield Some(DiscRequest) to Session::run (drops lock for VFS read)
```

Why `1,024 EE ticks` (`3.47 µs`) works cleanly:
- Gives `R5900` and `R3000A` bursts of hundreds of uninterrupted instructions, keeping loop skippers effective and host branch predictors warm.
- Immediate early-exit on `EE -> SIF` writes means `EE -> IOP` RPC latency has **zero** artificial quantum delay, while `IOP -> EE` asynchronous replies arrive within at most `3.47 µs` (`< 0.06` scanlines)—well inside real hardware bus/DMA service variance.

---

## 5. Emotion Engine CPU (`crates/cpu-r5900`) and Vector Units (`VU0` / `VU1`)

### 5.1 R5900 Core State and ISA Scope

`crates/cpu-r5900` is `#![no_std]` with zero heap dependencies:

```rust
#[repr(C, align(64))]
pub struct Cpu {
    pub gpr: [u128; 32],        // gpr[0] == 0; 64-bit MIPS ops sign-extend bits 0..63, preserve 64..127
    pub pc: u32,
    pub next_pc: u32,
    pub hi: u64,                // Pipeline 0 HI
    pub lo: u64,                // Pipeline 0 LO
    pub hi1: u64,               // Pipeline 1 HI1 (MULT1, DIV1, MADD1, etc.)
    pub lo1: u64,               // Pipeline 1 LO1
    pub sa: u32,                // Funnel shift byte/half/word amount (MTSAB, MTSAH, QFSRV)
    delay_slot: Option<DelaySlot>,
    ll_bit: bool,
    pub cop0: Cop0,
    pub fpu: Fpu,               // COP1 single-precision non-IEEE FPU
    decoded: [DecodedEntry; 512], // Derived instruction cache, excluded from serialized State
}
```

Complete instruction groups implemented in Tier 1 (`Cpu::step`) and Tier 2 (`run_plain_until_scalar`):

1. **MIPS III 64-bit Base + R5900 Integer Extensions**:
   - Standard 32-bit/64-bit ALU, shifts (`DSLL`, `DSRL`, `DSRA`, `DSLL32`, etc.), branches (including `BLTZL`/`BGEZL`/`BEQL`/`BNEL` branch-likely nullification), loads/stores (`LB`..`LD`, `LWL`/`LWR`, `LDL`/`LDR`, `SWL`/`SWR`, `SDL`/`SDR`), `MOVZ`/`MOVN`, `SYSCALL`, `BREAK`, `SYNC`, `PREF`, `CACHE`.
   - R5900 Pipeline-1 integer ops: `MULT` (3-operand `rd` form!), `MULTU`, `MADD`, `MADDU`, `MULT1`, `MULTU1`, `DIV1`, `DIVU1`, `MADD1`, `MADDU1`, `MFHI1`, `MTHI1`, `MFLO1`, `MTLO1`, `MFSA`, `MTSA`, `MTSAB`, `MTSAH`.
   - 128-bit quadword memory ops: `LQ` (aligns address `& !0xf`) and `SQ` (aligns address `& !0xf`).
2. **R5900 128-bit Multimedia Instructions (`MMI`, `MMI0`, `MMI1`, `MMI2`, `MMI3`)**:
   - Packed 8/16/32/64-bit saturating & wrapping add/sub/max/min (`PADDB`/`H`/`W`, `PADDSB`/`H`/`W`, `PADDUB`/`H`/`W`, `PSUB*`, `PMAXH`/`W`, `PMINH`/`W`, `PABSH`/`W`, `PADSBH`).
   - Packed multiply/MAC/divide (`PMULTH`, `PMADDH`, `PMSUBH`, `PHMADH`, `PHMSBH`, `PMULTW`/`UW`, `PMADDW`/`UW`, `PDIVW`/`UW`, `PDIVBW`, `PMFHI`/`LO`, `PMTHI`/`LO`, `PMFHL.*`, `PMTHL.LW`).
   - Packed permute, pack/unpack, logic, and funnel shift (`PCPYLD`, `PCPYUD`, `PCPYH`, `PEXTLB`/`H`/`W`, `PEXTUB`/`H`/`W`, `PEXT5`, `PPACB`/`H`/`W`, `PPAC5`, `PINTH`, `PINTEH`, `PROT3W`, `PEXEH`/`W`, `PREVH`, `PAND`, `POR`, `PXOR`, `PNOR`, `PCEQB`/`H`/`W`, `PCGTB`/`H`/`W`, `PLZCW`, `PSLLH`/`W`/`VW`, `PSRL*`, `PSRA*`, `QFSRV`).
3. **`COP0` System Control and TLB**:
   - Registers: `Index`, `Random`, `EntryLo0`, `EntryLo1`, `Context`, `PageMask`, `Wired`, `BadVAddr`, `Count` (increments at `294.912 MHz`), `EntryHi`, `Compare`, `Status` (`IE`, `EXL`, `ERL`, `KSU`, `IM2`/`IM3`/`IM7`, `EIE` bit 16 master interrupt enable, `EDI` bit 17 `EI`/`DI` user enable, `BEM`), `Cause`, `EPC`, `PRId` (`0x0000_2e20`), `Config`, `BadPAddr`, `TagLo`/`TagHi`, `ErrorEPC`.
   - `EI` and `DI` instructions (atomic `Status.EIE` toggle without privilege fault when `Status.EDI == 1` or in kernel mode).
   - 48-entry variable-page-size TLB (`4 KiB` to `16 MiB` + `S` scratchpad bit for `0x7000_0000..0x7000_3fff`).
   - Flattened `BurstAccess` translation table: caches page class (`DirectRam`, `UncachedAccelRam`, `Scratchpad`, `Rom0`, `MmioOrUnmapped`) per `4 KiB` virtual page for the active `(KSU, EXL, ERL, ASID)` tuple so in-burst instruction fetches and `LQ`/`SQ`/`LW`/`SW`/`LD`/`SD` cost a single array lookup with zero TLB CAM scans.

### 5.2 Exact PS2 Non-IEEE Float Arithmetic (`ps2_f32`)

PS2's `COP1` FPU and `VU0`/`VU1` do **not** implement IEEE 754 `Inf`, `NaN`, subnormals, or round-to-nearest-even. Diverging here causes physics explosions, matrix NaNs, and clipped geometry in PS2 titles.

`cpu_r5900::float` defines a single canonical implementation shared by `COP1` and `VuCore`:
- **Subnormal Flush**: Any input or output with biased exponent `0x00` flushes mantissa to `0`, preserving the sign bit (`±0.0`).
- **Exponent `0xff` Values**: Treated as normal finite numbers with biased exponent `255` (`2^128 × (1 + mantissa / 2^23)`), never `NaN` or `Inf`.
- **Overflow / Underflow Clamping**: Overflow saturates to `±MAX_FLOAT` (`0x7fff_ffff` or `0xffff_ffff`) and sets `O` (overflow); underflow flushes to `±0.0` and sets `U` (underflow).
- **Rounding**: Round-toward-zero (truncation). Hardware `DIV`/`SQRT`/`RSQRT` follow the bit-accurate PS2 Newton-Raphson / Goldschmidt mantissa behavior within documented hardware ULP bounds, setting `I` (invalid, e.g., `sqrt(-x)` computes `sqrt(|x|)`) and `D` (divide-by-zero saturates to `±MAX_FLOAT`).
- **Host SIMD Fast Path**: `ps2_f32x4` runs 4-lane operations in ARM64 NEON (`float32x4_t` with `FZ` flush-to-zero) or x86_64 SSE2 (`_mm_*_ps` with `FTZ`/`DAZ`), checking `(bits & 0x7f80_0000) == 0x7f80_0000` only on the rare overflow lane to clamp `Inf`/`NaN` back to `±0x7fff_ffff` and fall back to exact `ps2_f32` when raw `0xff`-exponent inputs appear.

### 5.3 Const-Generic Vector Unit Engine (`VuCore<CODE_BYTES, DATA_BYTES>`)

```rust
pub type Vu0 = VuCore<4096, 4096>;     // 4 KiB Micro Mem, 4 KiB Data Mem (VU Mem 0)
pub type Vu1 = VuCore<16384, 16384>;   // 16 KiB Micro Mem, 16 KiB Data Mem (VU Mem 1)
```

- **State**: `vf: [[u32; 4]; 32]` (`vf[0] = [0, 0, 0, 0x3f80_0000]`), `vi: [u16; 16]` (`vi[0] = 0`), `acc: [u32; 4]`, `q: u32`, `p: u32` (`VU1` EFU), `i: u32`, `r: u32` (23-bit LFSR prefixed with `0x3f80_0000`), `mac_flags: u16`, `status_flags: u16`, `clip_flags: u32` (24-bit 6-judgment shift register), `pc: u16`, 4-slot FMAC write/flag latency ring, and `fdiv`/`efu` countdown timers (`7..29` VU cycles).
- **Dual-Issue Micro Cycle**:
  - Fetches one aligned 64-bit micro-instruction (`upper: u32` at `+4`, `lower: u32` at `+0`).
  - Checks `Upper` bit 31 (`I` bit: `Lower` is a 32-bit `I`-register float constant rather than an instruction), `E` bit (program end after delay slot), `M`/`D`/`T` stop bits.
  - Resolves true RAW/WAW register and `MAC`/`Status`/`CLIP` flag pipeline hazards (`FSSET`/`FMAND`/`FCEQ`/`IBEQ` reading results in flight), executes `Upper` (4-lane `ADD`/`SUB`/`MUL`/`MADD`/`MSUB`/`MAX`/`MINI`/`OPMULA`/`OPMSUB`/`CLIP`/`ITOF*`/`FTOI*`/`ABS`) alongside `Lower` (`DIV`/`SQRT`/`RSQRT`, `EFU` `ESIN`/`EATAN`/`EEXP`/`ELENG`/`ERCPR` on `VU1`, `VI` integer ALU, `LQ`/`SQ`/`LQI`/`SQI`/`LQD`/`SQD`/`ILW`/`ISW`/`MFIR`/`MTIR`, `RINIT`/`RNEXT`/`RGET`/`RXOR`, branches with 1 delay slot, and `XGKICK` on `VU1`).
- **`COP2` Macro Mode**: `R5900` `COP2` instructions invoke `Vu0`'s `Upper` pipeline arithmetic helpers and control/data transfer paths (`QMFC2`, `QMTC2`, `CFC2`, `CTC2`, `LQC2`, `SQC2`, `BC2F`/`BC2T` testing `VPU-STAT.VBS0`), ensuring macro and micro execution share 100% of vector math and flag semantics.

---

## 6. Emotion Engine Memory Map, Data Routers, and Peripherals

### 6.1 EE Physical and Virtual Address Decode

| Physical Range | Virtual Aliases | Backing / Device |
| --- | --- | --- |
| `0x0000_0000..=0x01ff_ffff` | `0x0000_0000` (TLB), `0x2000_0000` (uncached), `0x3000_0000` (uncached accel), `0x8000_0000` (`KSEG0`), `0xa000_0000` (`KSEG1`) | `32 MiB` EE Main RAM (`PageRam<{32 << 20}>`) |
| `0x1000_0000..=0x1000_183f` | `KSEG1` / TLB I/O | `EE Timers` `T0..T3` (`COUNT`, `MODE`, `COMP`, `HOLD` on `T0`/`T1`) |
| `0x1000_2000..=0x1000_203f` | `KSEG1` / TLB I/O | `IPU` (`IPU_CMD`, `IPU_CTRL`, `IPU_BP`, `IPU_TOP`) |
| `0x1000_3000..=0x1000_30af` | `KSEG1` / TLB I/O | `GIF` (`GIF_CTRL`, `GIF_MODE`, `GIF_STAT`, `GIF_TAG0..3`, `GIF_CNT`, `GIF_P3CNT`, `GIF_P3TAG`) |
| `0x1000_3800..=0x1000_3c9f` | `KSEG1` / TLB I/O | `VIF0` (`0x3800`) and `VIF1` (`0x3c00`) control/status/row/col/mask registers |
| `0x1000_4000..=0x1000_7fff` | `KSEG1` / TLB I/O | `VIF0 FIFO` (`0x4000`), `VIF1 FIFO` (`0x5000`), `GIF FIFO` (`0x6000`), `IPU out/in FIFO` (`0x7000`/`0x7010`) |
| `0x1000_8000..=0x1000_e05f` | `KSEG1` / TLB I/O | `EE DMAC` 10 channels + `D_CTRL`, `D_STAT`, `D_PCR`, `D_SQWC`, `D_RBSR`, `D_RBOR`, `D_STADR`, `D_ENABLER`/`W` |
| `0x1000_f000..=0x1000_f59f` | `KSEG1` / TLB I/O | `EE INTC` (`I_STAT`, `I_MASK`), `SIO` debug UART (`0xf180` TX sink for test logs!), `SIF`/`SBUS` (`0xf200`), `MCH` RDRAM init stubs (`0xf430`/`0xf440`), `DMAC D_ENABLEW` (`0xf590`) |
| `0x1100_0000..=0x1100_ffff` | `KSEG1` / TLB I/O | `VU0` Micro/Data (`0x1100_0000..0x7fff`) & `VU1` Micro/Data (`0x1100_8000..0xffff`) CPU apertures |
| `0x1200_0000..=0x1200_108f` | `KSEG1` / TLB I/O | `GS` Privileged Registers (`PMODE`, `SMODE1`/`2`, `SRFSH`, `SYNCH*`, `SYNCV`, `DISPFB1`/`2`, `DISPLAY1`/`2`, `EXTBUF`, `EXTDATA`, `EXTWRITE`, `BGCOLOR`, `CSR`, `IMR`, `BUSDIR`, `SIGLBLID`) |
| `0x1c00_0000..=0x1c1f_ffff` | `KSEG1` / TLB I/O | Read/write window into `2 MiB` `IOP RAM` (used by EE kernel during boot/SIF init) |
| `0x1fc0_0000..=0x1fff_ffff` | `0xbfc0_0000` (`KSEG1` reset vector), `0x9fc0_0000` | `4 MiB` `ROM0` System Firmware (`PageRam<{4 << 20}>`) + `ROM1`/`EROOM` unmapped `0` stubs |
| Scratchpad (`SPRAM`) | `0x7000_0000..=0x7000_3fff` (via TLB `S` bit) | `16 KiB` zero-wait Scratchpad RAM (`[u8; 16384]`) |

### 6.2 EE 10-Channel 128-Bit `DMAC` (`ps2/dmac.rs`)

- **Channels**: `0: VIF0`, `1: VIF1`, `2: GIF`, `3: fromIPU`, `4: toIPU`, `5: SIF0 (IOP->EE)`, `6: SIF1 (EE->IOP)`, `7: SIF2`, `8: fromSPR`, `9: toSPR`.
- **Modes**:
  - `Normal` (`MOD = 0`): Transfers `QWC` quadwords linearly from `MADR` (or `SPRAM` if `MADR[31] == 1`, or `SADR` on `Ch8`/`Ch9`), supporting `D_SQWC` skip/transfer interleaving on `SPR` channels.
  - `Chain` (`MOD = 1`): Source-chain (`Ch1`, `Ch2`, `Ch4`, `Ch6`, `Ch9`) reads 128-bit `DMAtag` from `TADR` (`QWC` bits `0..15`, `PCE` bits `26..27`, `ID` bits `28..30`, `IRQ` bit 31, `ADDR` bits `32..62`, `SPR` bit 63, upper 64 bits forwarded to `VIF` when `CHCR.TTE == 1`):
    - `0 (refe)`: Transfer `QWC` from `ADDR`, advance `TADR += 16`, end chain.
    - `1 (cnt)`: Transfer `QWC` following tag (`TADR + 16`), next tag at `TADR + 16 + QWC * 16`.
    - `2 (next)`: Transfer `QWC` following tag, next tag at `ADDR`.
    - `3 (ref)`: Transfer `QWC` from `ADDR`, next tag at `TADR + 16`.
    - `4 (refs)`: Same as `ref` with stall-control check against `D_STADR`.
    - `5 (call)`: Transfer `QWC` following tag, push next address onto 2-deep `ASR0`/`ASR1`, jump `TADR = ADDR`.
    - `6 (ret)`: Transfer `QWC` following tag, pop `TADR` from `ASR0`/`ASR1` (or end chain if stack empty).
    - `7 (end)`: Transfer `QWC` following tag, end chain.
    - Destination-chain (`Ch0` N/A, `Ch5 SIF0`, `Ch8 fromSPR`): Pulls `DMAtag` from incoming FIFO stream (`cnts`/`cnt`/`end`).
  - `Interleave` (`MOD = 2`): Transfers `SQWC.TQWC` quadwords, skips `SQWC.SQWC` quadwords.
- **`MFIFO` Ring (`D_CTRL.MFD`)**: Drains `Ch8 (to/fromSPR)` writes into the power-of-two ring buffer `[D_RBOR .. D_RBOR + D_RBSR + 16]` automatically into `Ch1 (VIF1)` or `Ch2 (GIF)` until `MADR == TADR` (`CIS`/`MEIS` empty/stall flags).
- **Interrupt Delivery (`INT1`)**: `D_STAT` low 16 bits hold active channel/stall/MFIFO/bus-error flags (write-1-to-clear); upper 16 bits hold channel masks (write-1-to-toggle!). Asserts R5900 `INT1` whenever `(D_STAT & 0xffff) & (D_STAT >> 16) != 0`.

### 6.3 `VIF0` / `VIF1` and `GIF` (`ps2/vif.rs`, `ps2/gif.rs`)

- **`VifCore<const IS_VIF1: bool>`**:
  - Processes 32-bit words from `DMAC` (`Ch0`/`Ch1`), `TTE` upper tag halves, or CPU writes to `VIF0_FIFO`/`VIF1_FIFO`.
  - Implements `STCYCL` (`CL`, `WL` skipping and filling patterns), `OFFSET`/`BASE`/`TOP`/`TOPS`/`ITOP` double-buffering (`VIF1`), `STMOD` (`0`: normal, `1`: offset+row addition, `2`: offset+row addition with writeback to `R0..R3`), `STMASK` (32-bit 2-bit-per-lane write-protect/Row/Col replacement table), `STROW`, `STCOL`, `MARK`, `MPG` (uploads 64-bit microinstructions into `VU0`/`VU1` code RAM), `FLUSHE`/`FLUSH`/`FLUSHA` (waits on `VU` micro execution and/or `GIF PATH1`/`PATH2`), `MSCAL`/`MSCALF`/`MSCNT` (launches `VU` micro execution at `imm * 8` or current `TPC`), `MSKPATH3` (gates `GIF PATH3` safely at `EOP`), and `DIRECT`/`DIRECTHL` (`VIF1 -> GIF PATH2`).
  - Implements all `UNPACK` formats (`S-32`, `S-16`, `S-8`, `V2-32`, `V2-16`, `V2-8`, `V3-32`, `V3-16`, `V3-8`, `V4-32`, `V4-16`, `V4-8`, `V4-5`) with zero/sign extension (`USN`), `FLG` (`TOPS` base addition), and `M` (`STMASK` application).
- **`GIF` (`0x1000_3000`)**:
  - Strict packet-boundary (`EOP` / `IMAGE` completion) arbitration: `PATH1` (`VU1 XGKICK`) > `PATH2` (`VIF1 DIRECT` / `DIRECTHL`, where `DIRECTHL` will not interrupt an in-progress `PATH3 IMAGE` transfer) > `PATH3` (`DMAC Ch2` / `GIF_FIFO`, gated by `VIF1 MSKPATH3` and `GIF_MODE.M3R` at `EOP` boundaries except when `GIF_MODE.IMT` intermittent mode yields every 8 quadwords during `IMAGE` transfers).
  - Parses 128-bit `GIFtag` (`NLOOP`, `EOP`, `PRE`, `PRIM`, `FLG`, `NREG`, `REGS`):
    - `FLG = 0 (PACKED)`: Unpacks 128-bit quadwords per descriptor (`0x0 PRIM`, `0x1 RGBAQ` latching `Q`, `0x2 ST` latching `Q`, `0x3 UV`, `0x4 XYZF2` vertex kick with `ADC` bit 111 no-draw check, `0x5 XYZ2` vertex kick, `0x6/0x7 TEX0_1/2`, `0x8/0x9 CLAMP_1/2`, `0xA FOG`, `0xC XYZF3` no-kick, `0xD XYZ3` no-kick, `0xE A+D` arbitrary GS register write, `0xF NOP`).
    - `FLG = 1 (REGLIST)`: Unpacks two 64-bit register values per quadword.
    - `FLG = 2 | 3 (IMAGE)`: Streams raw 128-bit quadwords directly into `GS HWREG` (`HOST->LOCAL` VRAM upload).

---

## 7. Reused IOP, Dual-Core `SPU2`, `SIF`, `CDVD`, and `SIO2`

### 7.1 IOP Bus and Extended `IopDevices` (`ps2/iop_bus.rs`)

The PS2 IOP runs `cpu_r3000a::Cpu` over `2 MiB` RAM (`0x0000_0000..=0x001f_ffff`), `1 KiB` scratchpad (`0x1f80_0000..=0x1f80_03ff`), shared `4 MiB` `ROM0` (`0x1fc0_0000..=0x1fff_ffff`), and an extended IOP peripheral bus:

- **Interrupts (`0x1f80_1070..0x1f80_107b`)**: Widens `devices::irq::Interrupts` to 26 active lines (`VBlankStart`, `Gpu`, `Cdvd`, `Dma`, `Timer0..2`, `Sio0`, `Sio1`, `Spu2`, `Pio`, `EvBlankEnd`, `Dvd`, `Pcmcia`, `Timer3..5`, `Sio2`, `FireWire`, `Usb`, `Sbus`) gated by `I_CTRL` (`0x1f80_1078` bit 0, which automatically clears to `0` on read!).
- **13-Channel `IOP DMAC` (`0x1f80_1080..0x1f80_10ff` & `0x1f80_1500..0x1f80_157f`)**: Reuses PS1's `Channel` (`MADR`, `BCR`, `CHCR`, `TADR` chain tags on `SIF0`/`SIF1`) across channels `0..6` (`DPCR`, `DICR`) and `7..12` (`DPCR2` `0x1570`, `DICR2` `0x1574`: `7: SPU2 Core 1`, `8: DEV9`, `9: SIF0 IOP->EE`, `10: SIF1 EE->IOP` with IOP tag-unpack headers, `11: SIO2in`, `12: SIO2out`).
- **IOP Timers `0..5`**: Timers `0..2` (`16-bit`, `0x1f80_1100..0x1128`) reuse `devices::timers` directly; Timers `3..5` (`32-bit`, `0x1f80_1480..0x14a8`, `SysClk` `/1`, `/8`, `/16`, `/256` or `HBlank`) reuse the parameterized `Series<u64>` horizon calculator.

### 7.2 Refactoring `crates/audio-spu` for PS1 `Spu` + PS2 `Spu2`

PS1 `Spu` and PS2 `Spu2` share identical voice synthesis and reverb DSP:

1. **Shared `SpuCore` inside [crates/audio-spu](../crates/audio-spu/src/lib.rs)**:
   - Parameterized over an address mask (`0x3_ffff` 18-bit halfword mask = `512 KiB` for PS1; `0xf_ffff` 20-bit halfword mask = `2 MiB` for PS2 `SPU2`) and an `&mut [u16]` Sound RAM slice.
   - Reuses `AdpcmFilter`, `Voice` (`24` voices per core), `EnvelopeClock` (ADSR + volume sweeps), `gaussian.rs` 4-tap interpolation table, LFSR noise generator, and `Reverb` (Schroeder/Moorer comb + APF + 39-tap half-band FIR).
   - Preserves **`SAMPLE_TICKS = 768`** unchanged (`33,868,800 / 44,100 == 768` on PS1; `36,864,000 / 48,000 == 768` on PS2 IOP!).
2. **`Spu2` Wrapper (`crates/audio-spu/src/spu2.rs`)**:
   - Owns one `PageRam<{2 << 20}>` (`1,048,576` `u16` words) and `cores: [SpuCore; 2]` mapped at IOP `0x1f90_0000..0x1f90_03ff` (Core 0) and `0x1f90_0400..0x1f90_07ff` (Core 1), handling PS2's rearranged `SPU2` register offsets (per-voice VP `0x000..0x17f`, `PMON`/`NON`/`VMIXL`/`VMIXR`/`MMIX`, `ENDX`, `TSA`/`IRQA` 32-bit halfword-pair registers, and AutoDMA FIFOs on IOP DMA `Ch4` for Core 0 and `Ch7` for Core 1).
   - Per 768-IOP-tick sample step:
     - Runs Core 0 (`24` voices + AutoDMA 0 + Reverb 0), writes Core 0 capture buffers (`0x0000..0x03ff` L, `0x0400..0x07ff` R).
     - Routes Core 0's wet+dry stereo output into Core 1's external mix input (`MMIX.SINER`/`SINEL`).
     - Runs Core 1 (`24` voices + AutoDMA 1 + Reverb 1), writes Core 1 capture buffers (`0x0800..0x0bff` L, `0x0c00..0x0fff` R), checks shared 20-bit `IRQA` watchpoints across both cores (latching IOP `IRQ 9`), and pushes the final clamped `48 kHz` stereo `[i16; 2]` sample frame.

### 7.3 `SIF`, `CDVD`, `SIO2`, and `MC2`

- **`SIF` / `SBUS` (`ps2/sif.rs`)**:
  - Models `MSCOM`, `SMCOM`, `MSFLG` (EE write-1-sets, IOP write-1-clears), `SMFLG` (IOP write-1-sets, EE write-1-clears), `CTRL`, `BD6`, plus two 32-quadword (`512` B) ring FIFOs (`SIF0`: IOP DMA Ch9 -> EE DMA Ch5; `SIF1`: EE DMA Ch6 -> IOP DMA Ch10).
  - Handles the Sony BIOS and game `SifIopReset` sequence cleanly (reloads IOP boot state or `IOPRP` modules via `SIF1` while keeping EE running and clearing `SMFLG` handshake bits (`0x10000`, `0x20000`, `0x40000`) as the real IOP kernel does).
- **`CDVD` (`ps2/cdvd.rs`)**:
  - Mapped at `0x1f40_2000..=0x1f40_2018` (`NCMD`, `NSTAT`/`NRDY`, `ERROR`, `BREAK`, `INTR_STAT`, `STATUS`, `TRAY`, `CRT_MIN`/`SEC`/`FRM`, `TYPE`, `SCMD`, `SRDY`, `SDATAIN`, `SDATAOUT`, `DEC_KEY`).
  - Reports media type from `Disc` (`0x14` PS2 DVD, `0x12` PS2 CD, `0x00` empty/open tray via `Disks`).
  - `N-commands`: `ReadCd` / `ReadDvd` / `DVDRead` compute seek + rotational sector latency (`~250..4,000` IOP ticks per sector depending on LBA delta and spindle speed), yield `DiscRequest::User2048(lba)` or `DiscRequest::Cd2352(lba)` to `Session::run` on cache miss, stream sector data through IOP `DMAC Ch3`, and assert IOP `IRQ 2` on completion.
  - `S-commands`: Deterministic RTC (`2004-01-01 00:00:00` JST + elapsed emulated seconds so save states remain bit-deterministic), Mechacon version (`0x03, 0x06, 0x02, 0x00`), `ReadModelName`, `OpenConfig`/`ReadConfig`/`WriteConfig`/`CloseConfig` over in-memory NVRAM blocks, and `ForbidDvdp`.
- **`SIO2` & `MC2` (`ps2/sio2.rs`, `ps2/mc2.rs`)**:
  - `SIO2` (`0x1f80_8200..=0x1f80_8280`) executes up to 16 queued `SEND3` transfer descriptors (`port 0..3`, baud, TX byte count, RX byte count), pulling command frames from `FIFO_IN` (or `IOP DMAC Ch11`) and writing device replies + `RECV1`/`RECV2`/`RECV3` connection/ACK status (`0x01100` connected, `0x1d100` disconnected) into `FIFO_OUT` (or `IOP DMAC Ch12`), asserting IOP `IRQ 17`.
  - Address `0x01` routes directly to the **reused `devices::sio::Pad`**, extended with `Controller::DualShock2`:
    - `0x41`: Button/pressure response mask query.
    - `0x45`: Model ID `0x03` (DualShock 2) in config mode (`0x01` in digital, `0x02`/`0x79` in analog+pressure).
    - `0x4F`: Configures 18-bit response mask enabling the 12 analog button-pressure bytes (`Right`, `Left`, `Up`, `Down`, `Triangle`, `Circle`, `Cross`, `Square`, `L1`, `R1`, `L2`, `R2`, synthesized deterministically as `0xff` pressed / `0x00` released from Libretro digital/trigger inputs).
  - Address `0x81` routes to `Mc2`: a pre-formatted `8 MiB` (`8,388,608` B data + `262,144` B internal ECC spare array, or raw `8 MiB` data backed by on-the-fly Hamming ECC spare computation so `retro_get_memory_data(MEMORY_SAVE_RAM)` exposes a clean standard `8,650,752` B `.ps2` card image with valid superblock `Sony PS2 Memory Card Format 1.2.0.0`, `512`-byte pages + `16`-byte spare ECC, `2`-page clusters, and root directory).

---

## 8. Graphics Synthesizer (`GS`) and `gpu-hal` Reuse Architecture

### 8.1 Canonical `4 MiB` Swizzled Resident VRAM

PS2's Graphics Synthesizer has `4 MiB` (`4,194,304` bytes = `1,048,576` 32-bit words) of embedded memory divided into `512` pages (`8 KiB` each), `32` blocks per page (`256 B` each), and `4` columns per block (`64 B` each).

Storing GS VRAM in its **exact hardware swizzled layout** inside both `PageRam<{4 << 20}>` (CPU mirror) and a single `4 MiB` GPU `StorageBuffer` (`VkBuffer` / `MTLBuffer`) yields major advantages on mobile GPUs:
- **Zero Texture-Cache Aliasing Bugs**: Games constantly render a `PSMCT32` buffer, upload a `PSMT8H` palette into the top 8 bits of a `PSMCT24` depth/color page, or reinterpret a `PSMZ24` Z-buffer as a `PSMT8` texture. Because draw shaders, transfer shaders, and texture fetchers all compute exact hardware word/bit addresses into the same `4 MiB` buffer (`ps2_gs_swizzle.glsl`), every format reinterpretation and sub-block CLUT placement works natively without lossy texture-cache invalidation or unswizzle copies.
- **Tiny Fixed Footprint**: `4 MiB` fits comfortably in mobile GPU L2/system-level cache on Apple Silicon, Adreno, and Mali.

Supported Pixel Storage Modes (`PSM`):
- Color / Framebuffer / Texture: `PSMCT32` (`0x00`), `PSMCT24` (`0x01`, preserves bits `24..31` untouched!), `PSMCT16` (`0x02`), `PSMCT16S` (`0x0A`).
- Indexed Texture: `PSMT8` (`0x13`), `PSMT4` (`0x14`), `PSMT8H` (`0x1B`, bits `24..31`), `PSMT4HL` (`0x24`, bits `24..27`), `PSMT4HH` (`0x2C`, bits `28..31`).
- Depth (`ZBUF` & Texture): `PSMZ32` (`0x30`), `PSMZ24` (`0x31`), `PSMZ16` (`0x32`), `PSMZ16S` (`0x3A`).

### 8.2 Tier 1 Portable Scalar Oracle (`gpu_hal::gs::Reference`)

Mirrors [crates/gpu-hal/src/raster.rs](../crates/gpu-hal/src/raster.rs)'s `Reference` rasterizer for PS1:
- Evaluates every `GsBatch` deterministically in pure safe Rust over `&mut [u32; 1_048_576]` + `clut_cache: [u16; 512]` (`1 KiB` internal CLUT RAM supporting both `CSM1` swizzled auto-load and `CSM2` `TEXCLUT` window load).
- Implements all 7 primitive topologies, 12.4 fixed-point `XYOFFSET` snapping, `SCISSOR` clipping, flat & Gouraud interpolation, `(S, T, Q)` perspective and `(U, V)` linear texel coordinates, `CLAMP` modes (`REPEAT`, `CLAMP`, `REGION_CLAMP`, `REGION_REPEAT`), `MMAG`/`MMIN` nearest & bilinear filtering + mipmap level selection (`TEX1` + `MIPTBP1`/`2`), `TEXA` alpha expansion, `TFX` (`MODULATE`, `DECAL`, `HIGHLIGHT`, `HIGHLIGHT2`), `FOG`, `TEST` (`ATST`, `AFAIL` `KEEP`/`FB_ONLY`/`ZB_ONLY`/`RGB_ONLY`, `DATE` destination-alpha bit test, `ZTST` `NEVER`/`ALWAYS`/`GEQUAL`/`GREATER`), `ALPHA` (`((A - B) * C >> 7) + D` with `COLCLAMP` saturating vs 8-bit wrap), `PABE` per-pixel MSB blend gate, `DTHE` `DIMX` 4×4 dithering, `FBA` alpha bit forcing, `FRAME.FBMSK` / `ZBUF.ZMSK` per-bit write masks, `HOST<->LOCAL` & `LOCAL->LOCAL` `BITBLTBUF`/`TRXPOS`/`TRXREG`/`TRXDIR` transfers, and `CRTC` dual-circuit `PMODE` scanout.

### 8.3 Tier 2 GPU-Resident Compute and Scanout Pipeline (`Vulkan` + `Metal`)

Built directly onto `gpu-hal`'s existing shader compiler and 8-slot submission infrastructure:

```text
GsBatch (Fixed-size repr(C), 8-slot ring, < 64 KiB SSBO block offsets verified by compile.py)
  │
  ├─ 1. ps2_gs_transfer.comp
  │     - Applies packed HOST->LOCAL uploads from retired slot suffix buffer into 4 MiB GS VRAM
  │     - Executes ordered LOCAL->LOCAL VRAM copies & CLUT cache reloads
  │
  ├─ 2. ps2_gs_bin.comp
  │     - Bins clipped primitives (Triangles, Sprites, Lines, Points) into 16x16 pixel screen tiles
  │     - Emits compact per-tile primitive index lists in guest submission order
  │
  ├─ 3. ps2_gs_draw.comp (1 workgroup = 1 16x16 screen tile = 256 invocations)
  │     - Loads active 16x16 tile's FRAME and ZBUF pixels from 4 MiB swizzled GS VRAM into shared memory
  │     - Iterates tile's binned primitives strictly in submission order:
  │         * Evaluates edge functions / barycentrics + perspective 1/Q + bilinear TEX/CLUT sample
  │         * Runs exact ATST -> AFAIL -> DATE -> ZTST -> (A-B)*C>>7+D -> DTHE -> FBA -> FBMSK/ZMSK
  │         * Self-aliasing barrier reload only if a mid-batch primitive samples the active render page
  │     - Flushes dirty tile words back to 4 MiB swizzled GS VRAM once at batch end
  │
  └─ 4. ps2_gs_scanout.comp / .frag
        - Samples DISPFB1/DISPLAY1 and DISPFB2/DISPLAY2 from 4 MiB swizzled GS VRAM
        - Applies CRTC PMODE dual-circuit merge (Circuit 1 alpha or fixed ALP + BGCOLOR)
        - Applies SMODE2 interlace field/frame weave or bob + Obelisk's shared Filter modes
        - Writes frontend VkImage (Vulkan v5) or RetroPal MTLTexture (Metal V1/V2)
```

Key mobile engineering advantages of this 16×16 tile-binned compute design:
- **Zero Per-Primitive Pipeline Barriers**: Hundreds or thousands of translucent PS2 particles, UI sprites, and `DATE` stencil passes execute inside fast on-chip workgroup shared memory (`2 KiB` per 16×16 tile for `RGBA32 + Z32`), writing out to the `4 MiB` VRAM buffer only once per tile per flush!
- **Adreno `< 64 KiB` Offset Compliance**: `GsBatch` separates `GsHeader` + `Primitives`, `DrawStates`, and packed upload suffix into distinct bound ranges aligned to `256` bytes (matching `DrawMaterials::MATERIAL_OFFSET` in [crates/gpu-hal/src/raster.rs](../crates/gpu-hal/src/raster.rs)), verified automatically at build time by `check_layout` in [compile.py](../crates/gpu-hal/shaders/compile.py).
- **Lazy 8 KiB Page Residency (`GsPageTiles: [u64; 8]`)**: Tracks the `512` `8 KiB` pages modified exclusively on the GPU. Normal 60 fps gameplay performs **zero GPU->CPU VRAM readbacks**. Only `TRXDIR == LOCAL->HOST` (guest CPU reading a specific rectangle), `retro_serialize`, or `before_vulkan_destroy` waits on the active fence and copies back the intersecting dirty pages.

---

## 9. Firmware, Direct `.elf` Boot, Save States, and Core Options

### 9.1 PS2 Firmware Discovery (`ps2/firmware.rs`)

- Uses the shared `FrontendVfs` + `system_directory(env)` path builder in [crates/obelisk-core-psx/src/firmware.rs](../crates/obelisk-core-psx/src/firmware.rs).
- Reads `4 MiB` (`4,194,304` B) `ROM0` dumps from the frontend system directory. Because retail PS2 consoles shipped across dozens of `SCPH-10000`..`SCPH-90010` revisions, validation verifies:
  1. Exact `4,194,304`-byte file size and valid MIPS reset branch instruction at offset `0`.
  2. Valid `ROMDIR` directory table starting with `RESET\0\0\0\0\0` and containing a well-formed 14-byte `ROMVER` entry (`VVVVRTYYYYMMDD`, e.g., `0160AC20020207`, where `R` identifies region: `J` -> `Japan`, `A` -> `NorthAmerica`, `E`/`H` -> `Europe`, `C` -> `Japan`/`Asia`).
- Conventional search slots in the system directory:
  - Region-matched first (`scph39001.bin` / `scph70012.bin` for North America; `scph39004.bin` / `scph70004.bin` for Europe; `scph39000.bin` / `scph70000.bin` / `scph10000.bin` for Japan; plus generic `ps2-bios.bin`).
  - Controlled by core option `obelisk_ps2_bios` (`auto` | `strict_region` | `any_region`).

### 9.2 Firmware-Free Direct `.elf` Boot (`ps2/hle_elf.rs`)

To match PS1's standalone `.exe` workflow—and allow `./scripts/build.sh check` to run full-stack PS2 CPU/VU/DMA/VIF/GIF/GS/SPU2 C probes with zero external copyrighted firmware—direct `.elf` content boots firmware-free:
1. Maps `32 MiB` user/kernel RAM (`0x0000_0000..0x01ff_ffff`), `SPRAM` (`0x7000_0000..0x7000_3fff`), and I/O registers in `COP0` TLB entries `0..15`.
2. Copies all `PT_LOAD` ELF segments validated by `obelisk-media` into guest RAM and zeroes `.bss` (`p_memsz > p_filesz`).
3. Installs a tiny (`< 4 KiB`), self-contained MIPS syscall/interrupt vector stub in kernel RAM (`0x8000_0000..0x8000_1000`) handling standard EE kernel syscalls used by standalone homebrew and conformance tests (`ResetEE`, `SetGsCrt`, `Exit`, `RFU060`/`InitMainThread`, `RFU061`/`InitHeap`, `FlushCache`, `GsGetIMR`/`GsPutIMR`, `EnableIntc`/`DisableIntc`, `AddIntcHandler`/`RemoveIntcHandler`, `EnableDmac`/`DisableDmac`, `AddDmacHandler`/`RemoveDmacHandler`, `CreateSema`/`SignalSema`/`WaitSema`/`PollSema`).
4. Sets `$sp = 0x01ff_f000`, `$gp = e_gp` (if present), `PC = e_entry`, and enters user/kernel execution.

### 9.3 Fixed `48 MiB` Save-State Envelope (`OBLKPS2\0`)

Extends [crates/obelisk-core-psx/src/playstation/state.rs](../crates/obelisk-core-psx/src/playstation/state.rs) with a console-specific envelope:

| Field | Offset / Size | Contents |
| --- | --- | --- |
| Magic | `0..8` (`8` B) | `b"OBLKPS2\0"` (distinct from PS1's `b"OBLKPS1\0"`) |
| Version | `8..12` (`4` B) | `1u32` (little-endian) |
| Payload Length | `12..16` (`4` B) | Byte length of `Stream::Write` payload (`~41.5 MiB`) |
| Payload CRC-32 | `16..20` (`4` B) | `CRC_32_ISO_HDLC` over `data[..len]` |
| Identity | `20..72` (`52` B) | `20` B machine/firmware/ELF SHA-1 + `20` B `Disks::state_identity()` + flags + controller port device IDs |
| Payload + Zero Pad | `72..50_331_648` | `32 MiB` EE RAM + `16 KiB` SPRAM + `2 MiB` IOP RAM + `4 MiB` GS VRAM + `2 MiB` SPU2 RAM + `40 KiB` VU0/VU1 RAM + CPU/COP0/FPU/DMAC/VIF/GIF/IPU/SIF/CDVD/SIO2/Timer/IRQ/GS registers, padded deterministically with `0` to `48 MiB` |

Just like PS1, `read_state` snapshots the active guest state into a temporary buffer before decoding; if decoding fails or leaves trailing bytes, the previous live state is restored in place so `ram_ptr()` and `card_ptr()` pointers held by the frontend never move or corrupt.

### 9.4 Core Options and Frontend Descriptors

| Option Key | Values (Default first) | Scope |
| --- | --- | --- |
| `obelisk_ps1_bios` | `auto\|sony\|openbios` | Existing PS1 firmware policy (unchanged) |
| `obelisk_ps2_bios` | `auto\|strict_region\|any_region` | PS2 `4 MiB` `ROM0` lookup policy |
| `obelisk_ps1_analog` | `digital\|analog` | Shared DualShock / DualShock 2 power-on analog LED state |
| `obelisk_ps1_filter` | `native\|pixel\|smooth\|sharp\|enhanced` | Shared scanout filter (applies to PS1 and non-interlaced/progressive PS2 modes <= `640×512`) |
| `obelisk_ps2_deinterlace` | `auto\|weave\|bob` | CRTC interlaced `SMODE2` scanout reconstruction mode |
| `obelisk_ps1_incomplete_disc` | `disabled\|enabled` | Existing PS1 incomplete-disc policy (unchanged) |
| `obelisk_ps1_trace` | `disabled\|enabled` | Emits field/scheduler/GPU telemetry lines for the active machine (`PS1` or `PS2`) |

---

## 10. Static Memory Budget and Mid-Tier Mobile Performance Design

| Allocation | Size | Lifetime & Ownership |
| --- | --- | --- |
| EE Main RAM (`PageRam<{32 << 20}>`) | `32.0 MiB` | Allocated once at PS2 load; untouched virtual pages remain unbacked by OS until written |
| IOP Main RAM (`PageRam<{2 << 20}>`) | `2.0 MiB` | Allocated once at PS2 load |
| System Firmware `ROM0` (`PageRam<{4 << 20}>`) | `4.0 MiB` | Allocated once on BIOS boot (`0 MiB` in direct `.elf` boot), shared read-only by EE & IOP |
| GS Local Memory CPU Mirror (`PageRam<{4 << 20}>`) | `4.0 MiB` | Allocated once at PS2 load; synchronized lazily via `GsPageTiles` |
| GS Resident GPU Buffer (`VkBuffer` / `MTLBuffer`) | `4.0 MiB` | Allocated once on graphics context creation |
| SPU2 Sound RAM (`PageRam<{2 << 20}>`) | `2.0 MiB` | Allocated once inside `Spu2` |
| MagicGate Memory Card `MC2` (`PageRam`) | `8.25 MiB` | Allocated once (`8 MiB` data + `256 KiB` ECC spare), exposed via `MEMORY_SAVE_RAM` |
| `VU0` (`8 KiB`) + `VU1` (`32 KiB`) + `SPRAM` (`16 KiB`) + FIFOs | `0.25 MiB` | Inline inside boxed `ps2::Machine` |
| 8-Slot `GsBatch` Ring (CPU + GPU Staging) | `~16.0 MiB` | `8 × 2 MiB` preallocated ring slots (primitives, draw states, tile bins, packed upload suffix) |
| **Steady-State PS2 Core Total** | **`~72.5 MiB`** | **`0` warm-frame allocations**; well below `< 250 MiB` mobile app RSS limit |

### 10.1 Four Pillars Sustaining 60 FPS Without a JIT on Mid-Tier Mobile

1. **O(1) Spin-Loop and Counted-Loop Elimination (`cpu-r5900` + `cpu-r3000a`)**: PS2 titles frequently burn 30–60% of nominal `294.912 MHz` EE cycles spinning on `GS CSR`, `DMAC CHCR.STR`, `VIF1_STAT`, or `SIF` flags. Extending `cpu-r3000a`'s proven `read_only_period` and `counted_loop` detectors to 64-bit R5900 collapses multi-thousand-cycle busy waits into a single clock jump to the next device deadline.
2. **Flat Page-Class Burst Execution**: `BurstAccess` resolves EE virtual addresses to direct Rust slices once per burst or `4 KiB` boundary, avoiding per-instruction TLB walks and MMIO switch dispatch on the ~95% of instructions hitting `32 MiB` RAM or `16 KiB` `SPRAM`.
3. **Native 128-Bit Host SIMD for `VuCore` and `MMI`**: `VU0`, `VU1`, and R5900 `MMI` map 1-to-1 onto single ARM64 NEON (`float32x4_t`, `int32x4_t`, `int16x8_t`, `int8x16_t`) and x86_64 SSE2 instructions, executing 4-way geometry transforms at near-native throughput even inside an interpreter loop.
4. **Tile-Binned GPU Compute Over Resident `4 MiB` Swizzled VRAM**: Offloads all triangle/sprite rasterization, bilinear/CLUT texture filtering, depth buffering, and PS2 alpha blending to the mobile GPU in 16×16 shared-memory tiles with zero per-frame VRAM readbacks and bounded 8-slot asynchronous submission overlap.

---

## 11. Phased Execution Roadmap and Verification Gates

Every phase keeps `./scripts/build.sh check` passing at every commit and preserves PS1 behavior verbatim.

### Phase 0 — Session Generalization, `Content::Ps2Elf`, and Dual-Core `Spu2` DSP
- **Files Created / Updated**:
  - Refactor [crates/audio-spu](../crates/audio-spu/src/lib.rs) into `SpuCore` + `Spu` (PS1 `512 KiB`) + `Spu2` (PS2 `2 MiB`, `48 kHz`, Core 0 -> Core 1 mix, dual AutoDMA).
  - Update [crates/obelisk-media/src/lib.rs](../crates/obelisk-media/src/lib.rs) and [iso.rs](../crates/obelisk-media/src/iso.rs) to retain `Console::Ps2` `product_region` and parse standalone `Content::Ps2Elf` + `PT_LOAD` segment descriptors.
  - Generalize [crates/obelisk-core-psx/src/lib.rs](../crates/obelisk-core-psx/src/lib.rs), [playstation.rs](../crates/obelisk-core-psx/src/playstation.rs), [playstation/state.rs](../crates/obelisk-core-psx/src/playstation/state.rs), [playstation/disks.rs](../crates/obelisk-core-psx/src/playstation/disks.rs), and [playstation_video.rs](../crates/obelisk-core-psx/src/playstation_video.rs) over `GuestMachine::{Ps1, Ps2}` (with `Ps2` initially returning the existing stub message until Phase 2 lands).
  - Parameterize [devices/irq.rs](../crates/obelisk-core-psx/src/devices/irq.rs) and [devices/timers.rs](../crates/obelisk-core-psx/src/devices/timers.rs) for 26-bit IOP IRQs and 32-bit IOP Timers 3–5.
- **Exit Gate**:
  - `100%` of existing PS1 unit tests, GTE vectors, save-state layout (`OBLKPS1\0`), and C release probes pass identically (`./scripts/build.sh check`).
  - Dedicated `Spu2` unit tests verify 48-voice ADPCM playback, Core 0 -> Core 1 cascade mixing, capture buffers (`0x0000..0x0fff`), 20-bit `IRQA` triggers, and exact `768`-IOP-tick `48 kHz` sample pacing.
  - `obelisk-media` unit tests verify standalone `.elf` parsing and >4 GiB DVD `BOOT2` region extraction.

### Phase 1 — `#![no_std]` `crates/cpu-r5900` and `VuCore` (`VU0` / `VU1`)
- **Files Created**:
  - `crates/cpu-r5900` (`lib.rs`, `float.rs`, `cop0.rs`, `cop1.rs`, `execute.rs`, `memory.rs`, `loop_skip.rs`, `vu/mod.rs`, `vu/upper.rs`, `vu/lower.rs`).
- **Exit Gate**:
  - Exhaustive unit and property/differential test suite covering:
    - 64-bit sign-extension preserving upper bits `64..127` vs 128-bit `LQ`/`SQ`/`MMI0..3` lane operations.
    - Pipeline-1 `MULT1`/`DIV1`/`MADD1` and 3-operand `MULT rd, rs, rt`.
    - `ps2_f32` non-IEEE subnormal flush, `0xff`-exponent arithmetic, saturating `±MAX_FLOAT` clamping, and scalar-vs-NEON/SSE2 equivalence.
    - `COP0` 48-entry TLB mapping, `SPRAM` scratchpad translation, and `EI`/`DI` (`Status.EIE`) interrupt gating.
    - `VuCore` dual-issue `Upper`+`Lower` execution, 4-stage FMAC flag/register hazards, `CLIP` shift register, `EFU`, `XGKICK` stall semantics, and `COP2` macro-vs-micro equivalence.
    - Differential equivalence between single-step `Cpu::step` and burst `Cpu::run_plain_until_scalar` (with `read_only_period` and `counted_loop` active) across randomized and loop-heavy instruction traces.

### Phase 2 — Direct-ELF EE Board, `DMAC`/`VIF`/`GIF`, and `gpu_hal::gs::Reference`
- **Files Created / Updated**:
  - `crates/gpu-hal/src/gs/` (`mod.rs`, `swizzle.rs`, `batch.rs`, `reference.rs`, `tiles.rs`).
  - `crates/obelisk-core-psx/src/ps2/` (`mod.rs`, `hle_elf.rs`, `ee_bus.rs`, `dmac.rs`, `vif.rs`, `gif.rs`, `scheduler.rs` EE side).
  - Route `Content::Ps2Elf` in `playstation::load` to `ps2::Machine::load_elf`.
- **Exit Gate**:
  - Unit tests for all `PSM` swizzle/unswizzle round-trips (`PSMCT32`/`24`/`16`/`16S`, `PSMT8`/`4`/`8H`/`4HL`/`4HH`, `PSMZ32`/`24`/`16`/`16S`), `EE DMAC` source/dest chains (`refe`/`cnt`/`next`/`ref`/`call`/`ret`/`end` + `MFIFO`), all 16 `VIF UNPACK` formats, `GIF PATH1`/`2`/`3` priority + `MSKPATH3` masking, and `gs::Reference` `ATST`/`AFAIL`/`DATE`/`ZTST`/`ALPHA`/`CRTC` merge rendering.
  - New C ABI release probe compiling and loading synthetic redistributable MIPS `.elf` programs through `libobelisk_psx_libretro`: exercises `EE DMAC -> VIF1 -> VU1 -> XGKICK -> GIF -> GS`, verifies non-black rendered frame pixels at `59.94` / `50.00` Hz, and verifies `OBLKPS2\0` (`48 MiB`) `retro_serialize` / `retro_unserialize` determinism and corrupt-state rollback.

### Phase 3 — Dual-CPU Co-Scheduler, Reused IOP, `SPU2`, `SIF`, `CDVD`, `SIO2`/`MC2`, and `ROM0` BIOS Boot
- **Files Created / Updated**:
  - `crates/obelisk-core-psx/src/ps2/` (`firmware.rs`, `iop_bus.rs`, `sif.rs`, `cdvd.rs`, `sio2.rs`, `mc2.rs`, `ipu.rs`, full EE/IOP `scheduler.rs`).
  - Extend `devices/sio/pad.rs` with DualShock 2 commands (`0x41`, `0x4F`, 12 pressure bytes) and `devices/iop.rs` / `devices/dma.rs` for 13-channel IOP DMAC.
  - Route `Console::Ps2` discs (`.iso`, `.chd`, `.bin`/`.cue`, `.m3u`) and `ROM0` firmware in `playstation::load`.
- **Exit Gate**:
  - Synthetic dual-CPU integration tests and C probes verifying:
    - `EE <-> SIF0/SIF1 <-> IOP` bidirectional RPC packet exchange and `SifIopReset` handshake.
    - `CDVD` `N-command` DVD (`2,048` B `.iso` and `chdman createhd`/`createdvd` `.chd`) and CD (`2,352` B) sector streaming via `FrontendVfs` reentrant lock-drop loop.
    - `SIO2` `SEND3` descriptor transfers driving DualShock 2 buttons, sticks, pressure bytes, motor rumble, and `8 MiB` `MC2` formatted page reads/writes + ECC verification.
    - `SPU2` `48 kHz` stereo PCM output through `retro_audio_sample_batch_t`.
    - `IPU` intra macroblock decode matching reference IDCT/RGB output.
  - Manual qualification with user-supplied `4 MiB` Sony `ROM0` firmware booting to the PS2 system browser and booting `BOOT2` DVD/CD media cleanly.

### Phase 4 — GPU-Resident `GS` Compute and `CRTC` Scanout (`Vulkan` + `Metal`)
- **Files Created / Updated**:
  - `crates/gpu-hal/shaders/` (`ps2_gs_swizzle.glsl`, `ps2_gs_transfer.comp`, `ps2_gs_bin.comp`, `ps2_gs_draw.comp`, `ps2_gs_scanout.comp`, updated `compile.py`).
  - `crates/gpu-hal/src/vulkan/ps2.rs`, updated `crates/gpu-hal/src/metal.rs` + Objective-C Metal bridge, and `playstation_video.rs` / `playstation_vulkan.rs` PS2 attachment.
- **Exit Gate**:
  - `compile.py` passes `glslc`, `spirv-val` (`vulkan1.1`), `< 64 KiB` Adreno SSBO layout reflection, and SPIRV-Cross Metal MSL translation for every `ps2_gs_*` kernel.
  - Differential pixel equivalence tests comparing `gs::Reference` against Vulkan (SwiftShader / Linux Khronos validation layer via `./scripts/build.sh vulkan`) and iOS Simulator Metal (`./scripts/build.sh ios-simulator`) across all `PSM` formats, render-to-texture + `PSMT8H` CLUT aliasing, `DATE` stencil passes, `LOCAL->HOST` partial page readback, Vulkan context reset/destroy VRAM checkpointing, and CRTC dual-circuit interlace scanout.
  - Zero warm-frame Rust allocations verified under custom counting allocator in integration benchmarks.

### Phase 5 — Mid-Tier Mobile Optimization and Physical Device Qualification
- **Scope**:
  - Profile per-field host attribution (`EE` burst vs scalar exits, `VU0`/`VU1` micro cycles, `DMAC`/`VIF`/`GIF` throughput, `IOP`/`SPU2` cost, `GS` tile binning & GPU queue wait intervals) using `obelisk_ps1_trace` extended for PS2.
  - Specialize fast-path GS compute tiles (opaque untextured fills, axis-aligned `Sprite` blits, `ZMSK`/`FBMSK`-free 32-bit targets) and tune `EE`/`IOP` slack horizon and `GsBatch` submission thresholds.
  - Execute full packaging gate (`./scripts/build.sh package macos ios ios-simulator android linux-x86_64 linux-aarch64 windows-x86_64`).
- **Exit Gate (Mandatory Physical Device Qualification)**:
  - **Android Adreno & Mali (`Vulkan`)**: Sustained `59.94` / `50.00` fields/s (`P95 <= 16 ms`), Khronos validation clean, zero storage-buffer offset wrapping or barrier artifacts, `< 250 MiB` total RSS.
  - **iPhone A12–A14 (`RetroPal Metal V2`)**: Sustained native cadence, zero thermal runaway or audio underruns over 30-minute continuous runs, clean app background/foreground context lifecycle and save-state round-trips.
  - Update [docs/architecture.md](architecture.md) and [docs/firmware.md](firmware.md) to reflect active PS2 support once qualification passes.
