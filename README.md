# Obelisk

Obelisk is a Rust Libretro core for PlayStation emulation. It builds one shared library, `obelisk_psx_libretro`, that a frontend loads through the standard C interface. The CPU interpreter runs without a JIT.

**PlayStation 1** is the primary target. The core runs standalone PS-X executables and boots discs through compatible firmware. It supports digital and DualShock input, memory cards, save states, disc swapping, and stereo audio. Game compatibility is still in development.

**PlayStation 2** support is experimental. You can play [Afterglow](docs/building.md#playable-ps2-example), an original homebrew driving game, as a standalone ELF or from a small test disc. The tested US and European ROM0 images reach the firmware menu. All eight [tested PS2 disc images](docs/firmware.md#retail-disc-tests) reached game output through the firmware. Disc boots use a graphics worker when available. Metal and Vulkan can draw simple geometry and copy eligible video fields. Scripted input reached gameplay in seven titles, including driving in Grand Theft Auto Vice City and an arena bout in Robot Wars. Tenchu reached a forest scene where player control remains unconfirmed. Games can still stall, show missing graphics or go silent. The reference interpreter runs below real time. See the [PS2 execution path and limitations](docs/architecture.md#experimental-ps2-execution).

## Build

Install stable Rust, Python 3.9 or newer, a native linker, `glslc`, `spirv-val` and `spirv-cross`. The [build guide](docs/building.md) covers platform prerequisites, offline use, packaging and tests.

```sh
./scripts/build.sh
```

Load the library from `target/release/` in a compatible frontend. Both consoles use Vulkan on desktop and Android and the RetroPal Metal texture interface on iOS. PS2 also accepts software XRGB8888 output. The frontend owns the window, input devices, audio playback and storage.

## Start a game

1. Put compatible firmware in the frontend's system directory.
2. Select the Obelisk core and open the disc. For a multi-track rip, select the CUE sheet so the core can locate every track.
3. Choose a display filter in the core options and reload the game to apply it. Native is the default.

To open the PS2 firmware menu, set **Console for no-content launch** to **ps2** and start the core without content. The default remains **ps1**.

For a standalone PS2 homebrew executable, open the `.elf` directly. This path needs no firmware and supports a limited set of kernel calls.

The [firmware and media guide](docs/firmware.md) lists recognized firmware, file formats and core options. The [architecture guide](docs/architecture.md) follows a field from input through CPU execution to video and audio delivery.

## Development

```sh
./scripts/build.sh test
./scripts/build.sh check
./scripts/clean.sh
```

The tests use synthetic programs and verified public hardware vectors. No retail games, firmware images, captured play sessions or compiled libraries are distributed here.

Obelisk is licensed under [Apache 2.0](LICENSE).
