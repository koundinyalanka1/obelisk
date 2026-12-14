# Obelisk

Obelisk is a Rust Libretro core with a JIT-less PlayStation interpreter. A frontend such as RetroPal supplies files, input, graphics and audio callbacks. Obelisk executes the guest and returns each emulated field. One library exports the ABI as `obelisk_psx_libretro`. It runs PS1 homebrew, recognized firmware and verified PS1 discs. Its PS2 path identifies media and stops before execution. [Entry points](crates/obelisk-core-psx/src/lib.rs) · [Content handling](crates/obelisk-media/src/lib.rs)

## Workspace

| Crate | Boundary |
|---|---|
| [obelisk-core-psx](crates/obelisk-core-psx/src) | Owns Libretro lifecycle, content routing, console bus, devices, field scheduling, save states and frontend callbacks. |
| [obelisk-abi](crates/obelisk-abi/src) | Defines C-compatible callback types, environment commands, Vulkan interfaces and the RetroPal Metal interface. |
| [obelisk-media](crates/obelisk-media/src) | Parses bounded media reads, tracks, CHD hunks, ISO filesystems and M3U playlists. Identifies console and boot program. |
| [cpu-r3000a](crates/cpu-r3000a/src) | Executes MIPS instructions, including branch and load delays, exceptions and COP2 operations through the machine's bus and coprocessor interfaces. |
| [emu-common](crates/emu-common/src) | Supplies shared primitives including state streams and SHA-1 identification. |
| [gpu-hal](crates/gpu-hal/src) | Turns prepared drawing work and display parameters into pixels via Vulkan or Metal. Includes the scalar reference used for comparisons. |
| [audio-spu](crates/audio-spu/src) | Models SPU voices, ADPCM, envelopes, interpolation, mixing and reverb. The board connects the registers, sound RAM, DMA and interrupts. |

## How a field runs

1. The frontend registers callbacks and loads content. The session obtains read-only VFS handles. A direct PS-X EXE supplies its own entry point. A PS1 disc requires compatible firmware, which starts at the reset vector with the disc mounted. Eject, replace and insert go through Libretro disk control. [Session](crates/obelisk-core-psx/src/playstation.rs) · [Disk lifecycle](crates/obelisk-core-psx/src/playstation/disks.rs) · [Firmware](docs/firmware.md)
2. At `retro_run`, Obelisk samples frontend input. The guest sees a digital pad or DualShock over SIO0 and accesses its memory card through the serial protocol. The session exposes card save RAM to the frontend. Device code also translates the guest's motor commands into frontend rumble. [Ports and cards](crates/obelisk-core-psx/src/devices/sio) · [Libretro input](crates/obelisk-core-psx/src/input.rs)
3. The board advances the R3000A and devices on guest time. Ordinary RAM operations can run together up to the next observable event. MMIO, exceptions, DMA bus ownership, COP2 dependencies and interrupt sampling constrain that work. The GTE transforms guest coordinates and colors. The MDEC decodes compressed image data. The CD controller reads sectors and routes CD audio. [Board and memory map](crates/obelisk-core-psx/src/ps1) · [Devices](crates/obelisk-core-psx/src/devices)
4. CPU writes or DMA2 send commands to the GPU. GP0 supplies drawing and transfers, GP1 controls display and GPU state. The board emulates command availability and raster timing. The renderer shades in guest order and scans out the requested display rectangle. iOS uses native Metal. Vulkan uses the device and queue negotiated with the frontend. [Geometry and synchronization](docs/ps1-geometry-checkpoint.md)
5. At the field boundary the session publishes geometry and timing changes, the image and stereo PCM. The SPU's 44.1 kHz sample schedule follows emulated time. NTSC/PAL field lengths and interlace affect how many samples are due. Audio can be delivered as a batch or individual samples. The frontend owns playback, pacing, presentation and persistence. [Raster timing](crates/obelisk-core-psx/src/devices/raster.rs) · [Field delivery](crates/obelisk-core-psx/src/playstation.rs)

Main RAM is 2 MiB, scratchpad is 1 KiB, firmware is 512 KiB and sound RAM is 512 KiB. GPU VRAM holds 1,024 × 512 16-bit words. A PS1 save state uses a fixed 4 MiB envelope at a field boundary, with a version, checksum and session identity covering the machine, mounted media and controller configuration. The reader checks compatibility before applying the state and can roll back a failed decode. The core advertises its achievement opt-out to the frontend. [Machine](crates/obelisk-core-psx/src/ps1/mod.rs) · [State format](crates/obelisk-core-psx/src/playstation/state.rs) · [ABI registration](crates/obelisk-core-psx/src/lib.rs)

### Geometry instructions inside a CPU burst

The board gives the interpreter a budget that ends at the next observable device event or field boundary. The interpreter can issue COP2 commands, transfer registers and access ordinary memory within that budget. It advances the GTE to each instruction's issue tick, then advances it through any remaining retired ticks. The board advances the other devices separately, so the GTE never receives those ticks twice.

A busy read or command stops the burst before it claims a retry. The single-instruction path handles the wait and interrupt sampling. The board arbitrates DMA before granting a new CPU turn. Memory-mapped I/O, cache isolation and faults also return to that path. A store into executable RAM changes the next fetch even through a different address mirror. [CPU execution](crates/cpu-r3000a/src/cop2.rs) · [GTE timing](crates/obelisk-core-psx/src/devices/gte/port.rs) · [Single-step comparisons](crates/obelisk-core-psx/src/devices/gte/port/tests.rs)

### CPU and DMA scheduling

At the start of each scheduler turn, the board resumes a held geometry access first. Otherwise the DMA controller selects a requesting channel once and immediately performs its transfer. A CPU turn between DMA units still permits exactly one instruction. When all channels are idle or stalled, the CPU can run until the earliest channel resumption, peripheral event, GPU deadline or field end.

An instruction that leaves the burst early for I/O uses the remaining bus grant for that tick. The next turn checks requests again, including those enabled by the I/O. No grant survives a device deadline, callback or state restoration. [Board scheduler](crates/obelisk-core-psx/src/ps1/mod.rs) · [DMA requests](crates/obelisk-core-psx/src/devices/dma.rs) · [Comparison with individual steps](crates/obelisk-core-psx/src/ps1/tests.rs)

## Memory and media boundaries

Guest addresses go through the board bus. It resolves RAM mirrors, the scratchpad at physical `0x1f800000`, I/O registers and firmware. DMA uses the same guest memory and device state. GP0 at `0x1f801810` carries drawing commands and transfer data. GP1 at `0x1f801814` controls display and reports status on reads. A CPU fast path must give up when an access can observe a device change, fault or depend on a pending load. [Address map](crates/obelisk-core-psx/src/ps1/bus.rs) · [CPU memory operations](crates/cpu-r3000a/src/memory.rs) · [DMA channels](crates/obelisk-core-psx/src/devices/dma.rs)

The media layer normalizes logical block reads across cooked ISO sectors, raw BIN/CUE tracks and standalone v5 CHDs. The CUE supplies track boundaries and audio layout. The CHD reader caches a decoded hunk. M3U supplies an ordered disc list. The ISO parser verifies the boot configuration and executable before console selection. VFS handles stay with the mounted disc across reset and close on eject or unload. [Tracks](crates/obelisk-media/src/tracks.rs) · [CHD reader](crates/obelisk-media/src/chd_image.rs) · [Playlist reader](crates/obelisk-media/src/playlist.rs) · [Frontend VFS](crates/obelisk-core-psx/src/vfs.rs)

## Development and evidence

Build from this repository's `main` with Rust 1.88 or newer. RetroPal's mobile build uses `--features geometry-timing`. The standalone default, scalar reference and diagnostic configurations serve different purposes. [Builds and toolchains](docs/building.md) · [Contributor instructions](AGENTS.md)

The 25-disc corpus records the actual scene, input timeline, firmware and comparison hashes. It includes races, fights, menus and transitions. The records distinguish unpaced core time, paced app presentation and physical handset measurements. [Scene table](docs/measurements/ps1-25-game-replays.md) · [Vulkan experiments](docs/measurements/ps1-geometry-queue.md) · [Current qualification](docs/session-handoff.md)
