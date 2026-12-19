# Build and verification

Run commands from the repository root in a POSIX shell. The two entry points are [build.sh](../scripts/build.sh) and [clean.sh](../scripts/clean.sh). Run either with `--help` to list its options.

## Host setup

Install Rust through rustup. The workspace selects the stable channel with rustfmt and Clippy. Use a C linker for the host and Python 3.9 or newer. Python helpers use the standard library.

The GPU build needs three host tools. `glslc` compiles GLSL, `spirv-val` validates the resulting modules, and `spirv-cross` checks buffer layouts and translates shaders for Metal. Put them on `PATH` or point `VULKAN_SDK` at an SDK containing them. The build also searches the Android NDK shader tools under `ANDROID_NDK_HOME` and `ANDROID_HOME`. Supply SPIRV-Cross separately if the NDK lacks it.

```sh
./scripts/build.sh
```

The host library lands in `target/release/`. Look for `libobelisk_psx_libretro.dylib` on macOS, `libobelisk_psx_libretro.so` on Linux or `obelisk_psx_libretro.dll` on Windows. The build generates shaders inside Cargo's output directory. Edit the GLSL in [gpu-hal](../crates/gpu-hal/shaders) and rebuild to change a kernel.

## Dependency and test inputs

The first build resolves Rust dependencies and creates a local `Cargo.lock`. Later commands use that resolution. Cleaning removes the lock, so a new resolution can select newer compatible transitive dependencies. Retain a copy of the lock alongside a release artifact if you need to reproduce that exact dependency graph.

To prepare for offline work, install the desired Rust targets and platform tools, then run the following while connected.

```sh
./scripts/build.sh prepare
```

This populates Cargo's cache and verifies the pinned Libretro headers and PlayStation GTE test table. The [input helper](../tests/bench-suite/inputs.py) checks SHA-256 digests and converts the table into 1,150 little-endian register cases under `target/test-inputs/`. The cases come from Jakub Czekański's [hardware tests](https://github.com/JaCzekanski/ps1-tests/tree/f727802fead11f1daa7549285548392ef87749cb/gte/test-all) under the [MIT license](../tests/bench-suite/fixtures/gte/LICENSE).

After preparation, `CARGO_NET_OFFLINE=true ./scripts/build.sh check` uses the local inputs. A downstream build invoking Cargo with `--locked --offline` also needs the lock and crate cache prepared in its checkout.

## Verification

| Command | Coverage |
| --- | --- |
| `./scripts/build.sh test` | Rust tests with default, fixed-clock, GPU timing and all-feature configurations, including the GTE vectors |
| `./scripts/build.sh check` | Formatting, Clippy, Rust tests, C probes against release libraries, and the host release build |
| `./scripts/build.sh diagnostic` | Separate diagnostic library under `target/diagnostic/release/` |
| `./scripts/build.sh vulkan` | Linux Vulkan diagnostic validation, including the local-read path |
| `./scripts/build.sh ios-simulator` | Rust tests and C probes in an iPhone simulator |
| `./scripts/build.sh android` | Rust tests and C probes on an Android device or emulator selected by `ANDROID_SERIAL` |
| `./scripts/build.sh cross` | Type checks for the Rust targets listed in the script |
| `./scripts/build.sh bench` | Serial host microbenchmarks |
| `./scripts/build.sh docs` | Rust API documentation under `target/doc/` |

The C release probes need a C compiler, Vulkan headers and loader, an available Vulkan driver, and MAME's `chdman` with CD and DVD creation support. They generate synthetic media in temporary directories. On macOS the probe can use the Android emulator's SwiftShader and NDK headers when `VULKAN_SDK` is unset. The Linux validation command additionally needs the Khronos validation layer and a driver with the required extensions.

The simulator requires Xcode, an installed iOS runtime and the `aarch64-apple-ios-sim` Rust target. Android tests require the NDK, adb and the Rust target for the device ABI. These tests check execution and the frontend interface. Measure sustained frame pacing, audio underruns, memory and temperature separately on physical hardware.

## Platform packages

Package builds validate the 25 exported entry points, library naming and applicable platform constraints. Files go under `target/dist/<platform>/`. The optional `SHA256SUMS` file is generated when a supported checksum tool is available.

```sh
rustup target add aarch64-apple-darwin x86_64-apple-darwin aarch64-apple-ios aarch64-apple-ios-sim
./scripts/build.sh package macos ios ios-simulator
```

Apple packaging requires Xcode on macOS. The macOS library includes Intel and Apple Silicon slices. The iOS device and simulator packages are separate arm64 builds. Use `package tvos` with the `aarch64-apple-tvos` target for tvOS.

```sh
rustup target add aarch64-linux-android armv7-linux-androideabi x86_64-linux-android i686-linux-android
./scripts/build.sh package android
```

Set `ANDROID_NDK_HOME` to the NDK directory or `ANDROID_HOME` to the SDK root. The Android build checks load-segment alignment for 16 KiB pages. Set `OBELISK_ANDROID_API` to override the default minimum API level of 21.

For Linux and Windows, use a matching native toolchain or configure a target linker. For example, `./scripts/build.sh package linux-x86_64` builds the x86-64 Linux library. Packaging also needs the LLVM binary inspection tools for the selected format.

## Cleanup

```sh
./scripts/clean.sh --dry-run
./scripts/clean.sh
```

Cleanup removes this checkout's `target/`, local lockfile and Python bytecode caches. It leaves the source, guides, toolchains and Cargo's global cache in place. A custom external `CARGO_TARGET_DIR` remains under its owner's control.
