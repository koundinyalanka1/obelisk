# Obelisk

Obelisk is a JIT-less Libretro core written in Rust. One library, `obelisk_psx_libretro`, will emulate both the PlayStation and PlayStation 2. It is loaded by existing Libretro frontends such as RetroArch; it is not a frontend.

## Status

Early development. The core runs BIOS-independent PS1 homebrew executables (`PS-X EXE`). That includes the R3000A CPU, interrupts, timers, DMA, GPU rendering of textured and blended polygons, rectangles, sprites, lines and VRAM copies, and the GTE for guest-projected, lit 3D geometry. It boots verified PS1 discs (ISO, BIN/CUE, CHD and M3U playlists) from the BIOS reset vector. Castlevania: Symphony of the Night reaches the opening scene with Richter Belmont. Need for Speed renders the Porsche and road during a race. Mortal Kombat – Special Forces renders the prison yard, and Tekken 3 renders Xiaoyu and Yoshimitsu in an Arcade Mode fight. Crash Bandicoot reaches N. Sanity Beach, Dragon Ball Z reaches its first battle, Doom reaches a first-person level with the incomplete-disc option, and Nightmare Creatures II reaches a street level. [Retail test results](docs/session-handoff.md#retail-ps1-disc-results). The drive plays CD-DA tracks and streams XA-ADPCM audio through the SPU. PS2 discs currently reach identification only. With no content, the default core can start a known Sony BIOS or OpenBIOS through the frontend’s system directory and read-only VFS. The tested Sony BIOS reaches its menu screen. The frontend can select a digital pad or DualShock in either port, including analog sticks and rumble. It persists memory card 1 as save RAM. The tested OpenBIOS finds no disc and waits. [Firmware setup](docs/firmware.md). PS1 save states preserve the machine, memory card and active disc position. A second memory card, full streaming qualification and PS2 execution remain open. See the [roadmap](AGENTS.md#roadmap-and-exit-gates).

## Platforms

| Platform | Core file |
|---|---|
| macOS (universal) | `obelisk_psx_libretro.dylib` |
| iOS, tvOS | `obelisk_psx_libretro_ios.dylib`, `obelisk_psx_libretro_tvos.dylib` |
| Android (arm64-v8a, armeabi-v7a, x86_64, x86) | `obelisk_psx_libretro_android.so` |
| Linux (x86_64, aarch64, armv7) | `obelisk_psx_libretro.so` |
| Windows (x86_64, i686) | `obelisk_psx_libretro.dll` |

Production PS1 rendering uses Vulkan on the frontend’s device and queue, or native Metal on iOS. On iOS, RetroPal lends Obelisk a command buffer and a texture for the completed field. Both backends use shaders built from the same drawing and scanout sources. [Rendering evidence](docs/session-handoff.md#production-ps1-rendering)

The test suite and conformance probes run on macOS, Linux, the iOS Simulator and Android. Mobile performance has not yet been measured on physical devices. [Retail disc results and timing](docs/session-handoff.md#ps1-disc-boot)

## Workspace

| Crate | Responsibility |
|---|---|
| `obelisk-core-psx` | Exports the core. `src/ps1/` owns the PS1 boot path, memory map and board wiring. `src/ps2/` exposes the IOP compatibility registers and handles verified PS2 disc status. `src/devices/` owns the guest peripherals, GTE, GPU command decoder and display clock. |
| `cpu-r3000a` | Executes guest CPU instructions and models exceptions and pipeline delays. |
| `audio-spu` | Decodes and mixes 24 ADPCM voices and CD audio, and implements sound RAM, transfers, capture and interrupts. |
| `gpu-hal` | Executes drawing and scanout on the frontend’s GPU. The independent CPU pixel oracle is available to tests, benchmarks and the firmware example. |
| `obelisk-media` | Reads disc containers and track layouts and identifies the boot executable using bounded reads. |
| `obelisk-abi` | Defines the C layouts for Libretro and the versioned RetroPal Metal interface. |
| `emu-common` | Provides aligned guest memory and SHA-1. |

The PS1 bus and `ps2::Ps1ModeIo` use the same device state and register dispatch for compatible serial, CD, DMA, timer, interrupt and sound hardware. The parity test exercises both interfaces, including DMA writes to RAM and CD interrupts. Native PS2 execution still requires the EE, GS, SIO2, CDVD and PS2-specific DMA channels. [Device wiring](crates/obelisk-core-psx/src/devices/iop.rs) · [IOP memory map](https://psi-rockin.github.io/ps2tek/#memorymap)

## Building

You need stable Rust (1.88 or newer). All dependencies are vendored, so builds work offline.

```sh
cargo build --release -p obelisk-core-psx     # this host's core, under target/release/
scripts/package.sh                            # this host, Libretro-named, under target/dist/
scripts/package.sh apple android              # macOS, iOS, tvOS and all Android ABIs
scripts/build.sh check                        # formatting, lints, tests and C ABI probes
```

Android packages need the Android NDK, and Apple packages need Xcode. [docs/building.md](docs/building.md) covers every platform, the verification stages, and on-device testing.

No BIOS, games or other copyrighted media are included or needed for the tests. Supply your own legally obtained content.

## License

Apache License 2.0; see [LICENSE](LICENSE). Vendored dependencies in `vendor/`, the pinned Libretro headers and the GTE test vectors keep their own licenses.
