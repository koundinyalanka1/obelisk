# Obelisk development status

Develop against `main`. RetroPal's submodule and its Android and iOS recipes select the same Obelisk source commit. The runtime described here includes the grouped Vulkan wait implementation introduced at `be503a1`. Archived timings retain the revision and platform used for each run. [Architecture](../README.md) · [Build and trace guide](building.md) · [Vulkan wait comparison](measurements/ps1-geometry-queue.md#vulkan-fence-waits-after-draw-batching)

## Verification receipt

| Evidence | Scope |
|---|---|
| Linux control at `48f7a90` | With Rust 1.88, release geometry timing and software Vulkan, all 25 restored scenes reproduced the expected rolling video, final PPM, full PCM and ending state in two 180-field passes. The archive includes 9,000 field observations and both binary hashes. [Control verification archive](measurements/ps1-linux-main-verification.zip) |
| Cold boot through RetroPal's VFS | With SCPH-5501 and the private Crash CHD, both runs reached N. Sanity Beach. At field 3779 the image was 512 × 240 with 108,401 nonblack pixels. PPM SHA-256 was `194656a8487d4a4ab1d966178bb1ebdb376e49c19b8c5b9e703892e6b75b7217`. [Cold-boot command](https://github.com/koundinyalanka1/yage/blob/main/docs/ARCHITECTURE.md#private-ps1-test-media) |
| Portable and cross-target checks | On Rust 1.100.1, 436 default workspace tests and 453 all-feature tests passed. Each suite had 11 ignored cases, including benchmarks. The geometry and counted-loop configuration passed release Cargo checks for Android arm64 and armv7 and for the arm64 iOS device and simulator targets. Apple framework linking, signing and execution require an Apple runner. [Commands and stages](building.md) |
| Stable-compiler field comparison | On Linux software Vulkan, all five builds reproduced the expected outputs in both orders for all 25 scenes. The stock build met a 16 ms P95 in both orders in one scene. The cache-line reduction trial did so in three. [Build definitions, Android measurements and raw samples](measurements/ps1-geometry-queue.md#cloud-comparison-on-the-shared-development-source) |
| Host-backed Android and Apple simulators | Opposite-order runs compared 25 scripted scenes. The historical tables identify which build and guest clock each row uses. [Cache-clear data](measurements/ps1-cache-clear-batches.csv) · [Grouped Vulkan waits](measurements/ps1-vulkan-fence-groups.csv) |
| Physical Android | Need for Speed exposed a real shader-indexing problem on Adreno. The historical six-session phone trace and 25-scene handset output comparison answer different questions. [Handset evidence](measurements/ps1-25-game-replays.md#physical-android-evidence) |

## Retail PS1 disc results

Twenty-five archived windows reproduce races, fights, streets, menus, pauses and transition screens. Extra routes go farther in some games, including scored play in Bust-A-Groove. With main RAM read waits enabled, a new SCPH-5501 boot accepted the language selection and continued past the memory-card prompt. The historical language-selector measurement uses the previous CPU timing. Sustained active play for every title on physical mid-tier Android and iOS devices remains unverified. A probe time under 16 ms and 60 successful app publications per second require separate measurements. [Per-disc scene table](measurements/ps1-25-game-replays.md) · [Additional routes](measurements/ps1-mobile-untextured-trial.zip)

<a id="ps1-disc-boot"></a>
<a id="phase-1j-checkpoint-on-macos-arm64"></a>
<a id="firmware-through-libretro-on-macos-arm64"></a>

## Firmware, content and drive

The loader verifies image bounds, boot records and executable format. A standalone EXE runs directly. The disc path keeps a reader and runs compatible firmware from reset. The actual SCPH-5501 reached its shell and memory-card screen. OpenBIOS can boot the generated test disc. Hardware drive reads, CDDA/XA audio and disk control are separate from filesystem identification. Disc identity and controller configuration contribute to state compatibility. [Firmware hashes and regions](firmware.md) · [Media reader](../crates/obelisk-media/src) · [Disk control](../crates/obelisk-core-psx/src/playstation/disks.rs)

<a id="phase-1l-a-empty-tray-cd-controller-on-macos-arm64"></a>
<a id="phase-1m-a-spu-registers-on-macos-arm64"></a>
<a id="first-voice-playback-increment"></a>

### CD and sound

The early drive fixture exercised command/response FIFOs and IRQ2 with an empty tray. Mounted-media tests add sector reads and transfers to RAM, XA decoding and CD audio. SPU tests cover register writes, sound RAM, transfer FIFO, DMA4 and IRQ9. Voice tests exercise ADPCM decoding, pitch, envelopes and mixing into 44.1 kHz stereo. A matching PCM file verifies guest-side output through the callback. The host audio queues determine playback latency and underruns. [CD controller](../crates/obelisk-core-psx/src/devices/cdrom.rs) · [SPU](../crates/audio-spu/src) · [Original device receipts](https://github.com/koundinyalanka1/obelisk/blob/be503a136c535e383efc17cdade0ded4cfb9fe55/docs/session-handoff.md#phase-1m-a-spu-registers-on-macos-arm64)

<a id="phase-1k-a-sio0-and-digital-pads-on-macos-arm64"></a>
<a id="phase-1k-b-memory-card-1-on-macos-arm64"></a>
<a id="phase-1k-c-dualshock-on-macos-arm64"></a>

### Controllers and persistence

SIO0 mediates the guest's serial transactions with digital pads, DualShock and card 1. Tests check byte timing, acknowledgements, pad configuration, analog reads and rumble mapping. The frontend persists the card through Libretro save RAM. Loading a field-boundary state must restore the controller and drive expectations as well as CPU and GPU state. [SIO devices](../crates/obelisk-core-psx/src/devices/sio) · [State reader](../crates/obelisk-core-psx/src/playstation/state.rs)

<a id="phase-1i-a-on-macos-arm64"></a>
<a id="phase-1i-b-lines-and-vram-copy-on-macos-arm64"></a>
<a id="phase-1i-b-gpu-info-and-irq1-on-macos-arm64"></a>
<a id="phase-1i-b-command-fifo-on-macos-arm64"></a>
<a id="phase-1i-b-command-costs-on-macos-arm64"></a>
<a id="1i-b-command-costs"></a>
<a id="phase-1i-c-display-modes-on-macos-arm64"></a>

## GPU commands and display

The primitive regressions cover sprites/rectangles, lines, indexed and direct-color textures, masks and overlapping VRAM copies. Command tests separately exercise GPU information reads, IRQ1, FIFO capacity, DMA direction and observable completion cost. Display-mode tests exercise PAL, NTSC, interlace, range changes and 24-bit scanout. The mobile geometry clock estimates primitive duration. Earlier hardware timing fits and their residual errors belong to the specific clock under test. [GPU regressions](../crates/obelisk-core-psx/src/devices/gpu) · [Rendering path](ps1-geometry-checkpoint.md) · [Historical GPU receipts](https://github.com/koundinyalanka1/obelisk/blob/be503a136c535e383efc17cdade0ded4cfb9fe55/docs/session-handoff.md#phase-1i-b-command-costs-on-macos-arm64)

<a id="ps1-field-deadlines-and-cpugpu-overlap--9-december-2026"></a>
<a id="shared-r3000a-ram-access--9-december-2026"></a>
<a id="shared-r3000a-word-loads-and-stores"></a>
<a id="r3000a-instruction-pairs-and-no-op-retirement"></a>

## CPU, DMA and field scheduling

The interpreter can retire ordinary instructions in batches. RAM fast paths preserve address behavior, load delays, exception handling and pending device deadlines. MMIO, DMA ownership, COP2 dependencies and interrupts may require individual retirement. Busy loops, GPU throughput and host wait counts measure different sources of elapsed field time. At a backward branch the interpreter can summarize complete laps of a RAM polling loop. It checks the instructions, RAM aliases and branch conditions using live memory. One RAM word must change by +1 or −1, registers and pipeline state must repeat, and the next device deadline limits the work. No proof survives the budget. The earlier experiment found qualifying loops in 14 archived scenes. [CPU implementation](../crates/cpu-r3000a/src) · [Scheduler comparisons](measurements/ps1-scheduler-replays.csv) · [Experimental loop data](measurements/ps1-counted-ram-loops.zip)

A successful PS1 CPU data load from main RAM takes six guest ticks, including one issue tick. This uses the [PSX-SPX main RAM access example](https://github.com/psx-spx/psx-spx.github.io/blob/6d7d1bc106a7e0b616b0330fe58401ab1ba57f0f/docs/cpuspecifications.md#L318-L321) as a fixed timing model. It applies to mirrored addresses, all load widths, unaligned word merges, discarded loads and LWC2. The five extra ticks do not apply to stores, instruction fetches, DMA, faults, scratchpad, ROM or device reads. Instruction-cache misses, bus contention and device-specific read delays still need separate modeling.

LWC2 queues its transfer after the bus delay. The GTE continues advancing during that interval, and the three-tick register transfer pipeline begins when data arrives. Bursts stop before an access that cannot fit. The scalar scheduler issues that instruction once and carries any unpaid ticks over a field boundary. A loop proof includes the wait for every load in every repeated lap. The CPU trace separates retired instructions, `ram_wait_ticks`, GTE stalls and DMA service. Host time uses separate counters. Compare speed at the same guest clock and compare output to scalar execution before using a new timing baseline.

## Remaining PS1 delivery contracts

A current physical qualification needs named devices, sustained interactive scenes, pacing, audio, memory and thermal measurements. Recheck firmware/region, disk changes, card persistence, save-state identity and input across the frontend lifecycle. The core's achievement flag is off. The application can identify a disc by hash independently of that flag. Model-specific timing or rendering faults need a guest-visible reproduction and a generic hardware-level fix. [Delivery criteria](../AGENTS.md) · [Current experiments](measurements/ps1-geometry-queue.md)

<a id="after-ps1-reference-ps2-before-optimization"></a>

## PS2 scope

The media parser recognizes a verified PS2 boot record and ELF. There is no executable PS2 machine in this core. The proposed EE, IOP, VU and GS implementation and its optimization sequence are roadmap items. RetroPal's Android PS2 runtime uses a separate core. [PS2 module](../crates/obelisk-core-psx/src/ps2) · [Project roadmap](../AGENTS.md)
