# Obelisk

Obelisk is a Rust Libretro core for PlayStation emulation. It builds one shared library, `obelisk_psx_libretro`, that a frontend loads through the standard C interface. The CPU interpreter runs without a JIT.

**PlayStation 1** is the active target. The core runs standalone PS-X executables and boots discs through compatible firmware. It supports digital and DualShock input, memory cards, save states, disc swapping, and stereo audio. Game compatibility is still in development.

**PlayStation 2** support currently ends at disc identification. The long-term goal is to run both consoles in the same library, sharing the media layer and compatible hardware while keeping each machine's timing and memory map separate.

## Build

Install stable Rust, Python 3.9 or newer, a native linker, `glslc`, `spirv-val` and `spirv-cross`. The [build guide](docs/building.md) covers platform prerequisites, offline use, packaging and tests.

```sh
./scripts/build.sh
```

Load the library from `target/release/` in a compatible frontend. PS1 uses Vulkan on desktop and Android. iOS uses the RetroPal Metal texture interface. The frontend owns the window, input devices, audio playback and storage.

## Start a game

1. Put compatible firmware in the frontend's system directory.
2. Select the Obelisk core and open the disc. For a multi-track rip, select the CUE sheet so the core can locate every track.
3. Choose a display filter in the core options and reload the game to apply it. Native is the default.

The [firmware and media guide](docs/firmware.md) lists recognized firmware, file formats and core options. The [architecture guide](docs/architecture.md) follows a field from input through CPU execution to video and audio delivery.

## Development

```sh
./scripts/build.sh test
./scripts/build.sh check
./scripts/clean.sh
```

The tests use synthetic programs and verified public hardware vectors. No retail games, firmware images, captured play sessions or compiled libraries are distributed here.

Obelisk is licensed under [Apache 2.0](LICENSE).
