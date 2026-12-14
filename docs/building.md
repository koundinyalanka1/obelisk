# Building and verifying Obelisk

Run these commands from the Obelisk workspace. Cargo uses the committed lockfile and vendored dependencies. An ordinary host build needs Rust 1.88 or newer and a linker. The C integration tests also need Python 3 and a C compiler. RetroPal builds its mobile core with the geometry clock and resident VRAM enabled. [Workspace manifest](../Cargo.toml) · [Core features](../crates/obelisk-core-psx/Cargo.toml)

```sh
cargo test --workspace --all-features --locked --offline
cargo build --release --locked --offline -p obelisk-core-psx --features geometry-timing
python3 tests/bench-suite/check_core.py --help
```

The Linux host output is `target/release/libobelisk_psx_libretro.so`. macOS produces a dylib. A plain `scripts/build.sh release` builds the standalone default configuration. Keep the feature set, toolchain and revision in any comparison between binaries.

The portable R3000A interpreter checks short polling loops in every build. There is no separate counted-loop feature flag. The scalar `Cpu::step` tests verify instruction boundaries, interrupts and memory. Run the CPU and PS1 board tests together with the mobile features.

```sh
cargo test --locked --offline -p cpu-r3000a -p obelisk-core-psx --features geometry-timing
```

## Verification stages

| Command | Scope and prerequisites |
|---|---|
| `scripts/build.sh check` | Formatting, Clippy, default and all-feature tests, C frontend checks and release build. |
| `scripts/build.sh msrv` | Staged Rust 1.88.0, including Android and iOS target checks. |
| `scripts/build.sh vulkan` | Strict Linux Vulkan diagnostic, validation layer and checked-in diagnostic shader bytes. |
| `scripts/build.sh bench` | Serial release microbenchmarks. |
| `scripts/build.sh cross` | Cargo checks for the supported target triples with their Rust standard libraries installed. |
| `scripts/build.sh android` | NDK, adb, Android device or AVD. Select a device using `ANDROID_SERIAL`. |
| `scripts/build.sh ios-simulator` | Apple Silicon Mac with Xcode and a bootable simulator. |
| `scripts/build.sh diagnostic` | Builds the dedicated diagnostic core. |
| `scripts/clean.sh --dry-run` | Lists generated outputs selected for cleaning. |

Stages accept multiple names in order. `all` expands to `check msrv bench vulkan`. For current arguments, target lists and tool locations inspect the scripts. [Stage definitions](../scripts/build.sh) · [Device frontend](../tests/bench-suite/check_device.py)

<a id="rust-188-toolchain"></a>

### Cloud Rust toolchain

The RetroPal cloud environment uses a single stable Rust installation for development, measurement and packaging. Activate the environment in each shell. Record the compiler and Cargo versions with each measurement.

```sh
. /workspace/.retropal-tools/activate.sh
rustc -Vv
cargo -V
rustup target list --installed
```

### Vulkan SDK

On Debian or Ubuntu, the Linux gameplay probe needs a Vulkan loader, development headers and an ICD. Mesa supplies a software Vulkan device on a cloud machine without a hardware GPU. The strict diagnostic stage also expects the validation layer and shader tools under `.tools/vk-sdk/usr`. Set `VK_DRIVER_FILES` to the installed Lavapipe ICD JSON when its name differs from the script default.

```sh
sudo apt-get install build-essential python3 libvulkan-dev mesa-vulkan-drivers
mkdir -p .tools/vk-sdk-packages
(cd .tools/vk-sdk-packages && apt-get download glslang-tools libvulkan-dev spirv-tools vulkan-tools vulkan-validationlayers)
for deb in .tools/vk-sdk-packages/*.deb; do dpkg-deb -x "$deb" .tools/vk-sdk; done
scripts/build.sh vulkan
```

The gameplay shader check is separate. With `glslc`, `spirv-cross` and `spirv-val` available, run the following after changing the PS1 GLSL. Omit `--check` to regenerate and review the checked-in SPIR-V and MSL. Both backends consume artifacts from the shared source. [PS1 shader generator](../crates/gpu-hal/shaders/compile_ps1.py)

```sh
python3 crates/gpu-hal/shaders/compile_ps1.py --check --spirv-val spirv-val
```

### CHD tools (optional)

Checked-in CHD fixtures run offline. Regeneration requires `chdman` from MAME tools, available as `mame-tools` on Debian/Ubuntu or `rom-tools` in Homebrew. Different encoders can produce different compressed files. Compare decoded sectors when reviewing a regenerated fixture. [Media fixtures](../tests/bench-suite/media_fixtures.py)

## Platform packages

`scripts/package.sh` emits standalone Libretro artifacts under `target/dist/<platform>`. Its checks include the 25 exported Libretro functions, install names or SONAME where applicable, and Android ELF alignment. Android needs the NDK. Apple packaging needs macOS and Xcode. Linux and Windows cross-builds need an appropriate linker. [Packaging rules](../scripts/package.sh)

| Package argument | Targets |
|---|---|
| `macos`, `ios`, `ios-simulator`, `tvos` | macOS universal, arm64 Apple device or simulator dylibs |
| `android` | arm64-v8a, armeabi-v7a, x86_64 and x86 shared objects |
| `linux-x86_64`, `linux-aarch64`, `linux-armv7` | Linux shared objects |
| `windows-x86_64`, `windows-i686` | Windows DLLs |

RetroPal has a separate packager. Android uses three Obelisk ABIs. iOS embeds a framework for the requested SDK. Its source receipts rely on the committed shared manifest. Use the frontend's build commands when verifying the binaries that go into RetroPal. [RetroPal build and probe instructions](https://github.com/koundinyalanka1/yage/blob/main/docs/ARCHITECTURE.md)

## Tracing gameplay

Set the core option `obelisk_ps1_trace=enabled` before loading content and provide the Libretro log callback. `PS1Trace` windows report CPU retirement and board/presentation time, GPU submissions, transfer bytes and measured GPU durations, synchronization, and audio/CD activity. Group by generation and field range. Use the matching timed-command counts to interpret GPU timing availability. Keep trace-enabled attribution separate from the uninstrumented measurement. [Trace fields](../crates/obelisk-core-psx/src/playstation/trace.rs) · [Retail replay protocol](measurements/ps1-25-game-replays.md)
