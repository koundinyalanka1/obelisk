# Building, verification and regenerating artifacts

Everything under `target/`, `.tools/` and `.venv/` can be regenerated and is not source. Production builds use Cargo and the vendored crates. Linking the iOS Metal backend also uses Xcode and the iOS SDK. The shaders are checked in so ordinary builds work offline.

The desktop PS1 release probes create a Vulkan device and read back the images returned by the core. On Linux use Vulkan development headers, a loader and an ICD. On macOS set `VULKAN_SDK`, or install the Android Studio emulator and NDK. The latter includes a host loader, SwiftShader and Vulkan headers. On Android the Vulkan test frontend is built for API 24 or newer.

To verify the PS1 shader assets and validate the generated modules, run `python3 crates/gpu-hal/shaders/compile_ps1.py --check --spirv-val spirv-val` with `glslc`, `spirv-cross` and `spirv-val` on PATH. Omit `--check` to regenerate after editing the GLSL. Metal compilation consumes the generated MSL directly on the frontend’s device. The machine-only firmware example uses `cargo run --release -p obelisk-core-psx --features reference --example firmware_bringup -- BIOS.bin`.

## Scripts

`scripts/build.sh` and `scripts/clean.sh` are POSIX `sh` scripts. Run them from a native macOS or Linux shell at any working directory; they `cd` to the workspace root. Every stage except `vulkan` runs on both hosts. The shared library is `libobelisk_psx_libretro.dylib` on macOS and `libobelisk_psx_libretro.so` on Linux.

```sh
scripts/build.sh                    # release core (default)
scripts/build.sh check              # full portable gate
scripts/build.sh check msrv bench   # stages run in the given order
scripts/clean.sh --dry-run          # list what would be removed
```

| Stage | Runs | Needs |
|---|---|---|
| `release` (default) | `cargo build --release -p obelisk-core-psx` → `target/release/libobelisk_psx_libretro.{dylib,so}` | `cargo` |
| `diagnostic` | The same build with `--features diagnostic` → `target/diagnostic/release/` | `cargo` |
| `check` | fmt, workspace Clippy (all targets/features), release Clippy for `obelisk-core-psx`, default and all-feature tests, `check_core.py` C probes, then `release` | `cargo`, `python3`, `cc` |
| `msrv` | Rust 1.88.0: all-feature tests, `check_core.py`, ARM64 Android and iOS `cargo check` into `target/msrv` | [`.tools/rustup-msrv`](#rust-188-toolchain) |
| `vulkan` | `check_vulkan.py --require-local` and `compile_shaders.py --check` | **Linux only**: [`.tools/vk-sdk`](#vulkan-sdk), Mesa llvmpipe ICD |
| `bench` | Serial release microbenchmarks (`--ignored --test-threads=1`) | `cargo` |
| `all` | `check msrv bench vulkan` | All of the above; on macOS it stops at `vulkan` after the other three stages |
| `package` | `scripts/package.sh` for this host → `target/dist/` (see [platform packages](#platform-packages)) | `cargo`, host linker |
| `cross` | `cargo check --all-targets --all-features` for all 16 release triples | Each target's Rust standard library (`rustup target add`) |
| `ios-simulator` | `check_device.py ios-simulator`: workspace tests and both C release probes inside an iOS Simulator | macOS, Xcode, `python3` |
| `android` | `check_device.py android`: workspace tests and both C release probes on a device or emulator | Android NDK, `adb`, `python3`; pick a device with `ANDROID_SERIAL` |

A stage stops with a pointer to this page if a prerequisite is missing. It never falls back to another toolchain or driver. All Cargo calls use `--locked --offline`. `OBELISK_TOOLS` relocates `.tools/`, `CARGO_TARGET_DIR` relocates Cargo output, and `VK_DRIVER_FILES` selects a different ICD.

These are host checks. They do not satisfy the 0D physical-device gate, and host microbenchmarks are not game or mobile speed (see [AGENTS.md](../AGENTS.md)).

## PS1 playtest trace

Set `obelisk_ps1_trace=enabled` before loading content and provide the standard Libretro log callback. Each `PS1Trace` window has four INFO records keyed by `gen`, `field` and the number of sampled fields `n`. The first field, each subsequent 120-field window and a new halt flush the counters. Successful reset and state restore start a fresh window. The trace uses bounded storage and the ordinary execution path with counters enabled. Trace data is excluded from save states.

| Record | Measurements |
|---|---|
| `cpu` | Ordinary and scalar retired instructions, exceptions, DMA steps, GTE wait ticks, PC, halt flag and core field wall-time percentiles. Board and present wall times are window totals in microseconds. |
| `gpu` | Submitted draw/fill/copy batches, spans and covered pixels, submitted batch bytes, VRAM transfer bytes and scanout staging bytes. GPU command durations use Vulkan query timestamps or Metal command-buffer start and end times. Each sum in nanoseconds has a matching timed-command count. A zero count means timing is unavailable for that sample. The sparse VRAM signature, display origin and GPU status can be compared at equivalent emulated fields. |
| `work` | The portable executor samples roughly one in 256 scheduler iterations. For ordinary-instruction batches (`plain`) and scalar steps including DMA, GTE and MMIO (`scalar`), it reports total calls, timed calls and the sum of sampled wall nanoseconds. Estimate time per call by dividing sample time by timed calls. `triangle_setup_ns` measures host polygon span construction. `enqueue_host_ns` includes marking destinations, uploading the draw, encoding and submission. `resolve_host_ns` covers native completion and result retrieval. Within it, `wait_host_ns` times the completion wait and `vram_copy_host_ns` times copying marked VRAM regions to the CPU. All are window totals. GPU work can overlap CPU execution, and a scalar step may issue GPU work. |
| `av` | Video dimensions, nominal field rate, stereo frames generated, nonzero stereo frames, peak sample magnitude, sector reads/errors, read wall time, last requested LBA and matched firmware. Packagers can embed the source revision via `OBELISK_REVISION` at compile time. |

For a matching `gen` and `field`, compare `gpu.download_bytes` (VRAM bytes copied) with `work.enclosing_bytes` (the equivalent full-row copy before region tracking). Both count completed readbacks. `gpu.stage_bytes` counts CPU-modified VRAM bytes staged before scanout. A field drawn from current GPU memory can report zero. When the enclosing count is positive, `1 - download_bytes / enclosing_bytes` gives the fraction of copy traffic avoided. Divide host times by `n` for cost per field.

The C release probe accepts `OBELISK_PROBE_TRACE=1` to exercise the same option. RetroPal adds device identity, observed run and publication rates, process and thread CPU time, memory and thermal readings to the same console capture. [RetroPal phone capture instructions](https://github.com/koundinyalanka1/yage/blob/main/docs/ARCHITECTURE.md#ps1-phone-playtests)

## Experimental PS1 GPU texture timing

Build a core with `cargo build --release --locked --offline -p obelisk-core-psx --features gpu-timing`. Add the target triple for an Android or iOS build. This feature moves texture cache transitions, palette loads and transparency-dependent draw timing to the native renderer. It is opt-in at build time. RetroPal's shipped core uses its existing timing path.

Build the GPU-resident renderer with `cargo build --release --locked --offline -p obelisk-core-psx --features geometry-timing`. It uses the frontend's Vulkan device on Android and native Metal on iOS. The guest clock charges textured spans by width, format and primitive type. Native shaders resolve the actual PS1 texels, palette, blending and cache state. The board still synchronizes for guest VRAM reads, CPU uploads, save states and frontend boundaries. The feature includes `resident-vram` and selects the geometry clock when combined with `gpu-timing`. Build with `gpu-timing` alone for the exact receipt experiment.

Build the fixed-clock VRAM experiment with `cargo build --release --locked --offline -p obelisk-core-psx --features resident-vram`. This build gathers native writes when the emulated machine needs CPU-visible pixels. Vulkan also checkpoints at frontend boundaries for graphics-context recovery. The standalone `gpu-timing` experiment keeps its own VRAM handling when both features are selected in the main tree. Use the archived patch to reproduce the separate geometry-clock trial. [Builds and replay results](measurements/ps1-resident-vram.md)

The `gpu` trace record includes `timing_lists`, the number of submitted GPU timing lists, `timing_list_texels`, the sampled positions in those lists, and `serial_timing_texels`, the sampled positions submitted to the ordered single-draw shader. A discarded or replayed prediction contributes to submitted work. The counters are zero in the default build.

To qualify the 25 archived scenes, build the operator C probe with the archive's `observer.patch` and link zlib. Supply its native renderer, the core, the frontend system directory and your local discs. Use a fresh output directory for each backend. It contains private state, images, audio, per-field timings and a CSV with the boot checksums. Each successful run verifies a fresh-boot state and runs the subsequent scene twice. Jobs greater than one are for correctness testing. Use one job on an idle machine for timing. [Archive and scene descriptions](measurements/ps1-25-game-replays.md)

```sh
python3 tests/bench-suite/ps1_retail_replays.py \
  --probe /path/to/operator-probe --core /path/to/libobelisk_psx_libretro.dylib \
  --system /path/to/system --discs /path/to/PS1 --output /tmp/obelisk-metal-results
```

## Platform packages

Libretro frontends load the core as a shared library with a platform-specific file name. `scripts/package.sh PLATFORM...` builds those files into `target/dist/<platform>/`, writes `target/dist/SHA256SUMS`, and rejects any artifact that does not:

- export exactly the 25 standard `retro_*` functions and nothing else;
- omit build-host paths (`--remap-path-prefix` rewrites panic locations to `obelisk/…`);
- carry a relocatable identity: install name `@rpath/<file>` on Apple, `SONAME` = file name on ELF;
- align every Android `LOAD` segment to 16 KiB, which Android 15+ devices with 16 KiB pages require.

| Platform | Rust target(s) | Output | Builds on |
|---|---|---|---|
| `macos` | `aarch64-apple-darwin` + `x86_64-apple-darwin` (universal) | `macos/obelisk_psx_libretro.dylib` | macOS + Xcode |
| `ios` | `aarch64-apple-ios` | `ios/obelisk_psx_libretro_ios.dylib` | macOS + Xcode |
| `ios-simulator` | `aarch64-apple-ios-sim` | `ios-simulator/obelisk_psx_libretro_ios.dylib` | macOS + Xcode |
| `tvos` | `aarch64-apple-tvos` | `tvos/obelisk_psx_libretro_tvos.dylib` | macOS + Xcode |
| `android` | `aarch64-linux-android`, `armv7-linux-androideabi`, `x86_64-linux-android`, `i686-linux-android` | `android/{arm64-v8a,armeabi-v7a,x86_64,x86}/obelisk_psx_libretro_android.so` | Any host with the Android NDK |
| `linux-x86_64`, `linux-aarch64`, `linux-armv7` | `*-unknown-linux-gnu` (`armv7-…-gnueabihf`) | `linux-<arch>/obelisk_psx_libretro.so` | Linux, or a cross linker (below) |
| `windows-x86_64`, `windows-i686` | `*-pc-windows-gnu` | `windows-<arch>/obelisk_psx_libretro.dll` | MSYS2/MinGW, or a cross linker (below) |

Groups: `apple`, `linux`, `windows`. Without arguments the script packages this host's platform. Install the Rust standard library for each target first, for example `rustup target add aarch64-apple-ios aarch64-linux-android`.

- **Apple:** the binaries are linker-signed ad hoc at most. App Store and device installs need the frontend to bundle the core and sign it with its own identity; iOS and tvOS only load code signed into the app. Minimum OS versions follow `MACOSX_DEPLOYMENT_TARGET`, `IPHONEOS_DEPLOYMENT_TARGET` and `TVOS_DEPLOYMENT_TARGET` (Rust defaults: macOS 10.12 x86_64 / 11.0 arm64, iOS and tvOS 10.0).
- **Android:** the NDK is found through `ANDROID_NDK_HOME`, `ANDROID_NDK_ROOT`, or the newest `ANDROID_HOME/ndk/<version>`. `OBELISK_ANDROID_API` sets the minimum API level (default 21). The libraries depend only on `libc.so` and `libdl.so`.
- **Linux and Windows from another host:** the script uses a configured `CARGO_TARGET_<TRIPLE>_LINKER`, a matching native toolchain, `x86_64-w64-mingw32-gcc`/`i686-w64-mingw32-gcc`, or [cargo-zigbuild](https://github.com/rust-cross/cargo-zigbuild) with `zig` (Linux builds then target glibc 2.17). Without one it stops and names the variable to set. On Windows itself, `cargo build --release -p obelisk-core-psx` with the default MSVC toolchain also produces `obelisk_psx_libretro.dll`.
- **Not packaged:** statically linked frontends (Emscripten/web, and homebrew console ports) need a `staticlib` build and their own toolchains; they are not supported yet.

Packaging is not qualification. `scripts/build.sh ios-simulator` and `scripts/build.sh android` run the full Rust workspace tests and both C release probes against libraries built for the device, inside the iOS Simulator or over `adb`. They exercise the device's OS loader, libc and ABI, not performance, presentation, memory or an independently maintained frontend, and they do not pass the 0D physical-device gate.

## Cleaning

`scripts/clean.sh` removes:

- `target/` (all Cargo output, probe build directories and temporary logs)
- `.venv/` (an editor-created Python environment; no project script needs it. VS Code recreates it on request. Close terminals that auto-activate it first.)
- `__pycache__/`, `.pytest_cache/` and `*.pyc` outside `vendor/`
- Leftover `crates/gpu-hal/shaders/tmp*` directories from an interrupted shader compile

`--tools` also deletes the staged prerequisites in `.tools/`, which must be downloaded again as described below. `--dry-run` only prints paths.

The script **never** removes these generated inputs. They are checked in so that normal builds and tests stay offline and tool-free:

| Checked-in artifact | Why it is kept | Regenerate with (needs network/tools) |
|---|---|---|
| `vendor/`, `Cargo.lock` | Offline, locked builds via `.cargo/config.toml` | `cargo vendor --locked --versioned-dirs vendor` with the source replacement temporarily disabled; review the diff |
| `crates/gpu-hal/shaders/*.spv` | Diagnostic builds embed them without a shader compiler | Stage the [Vulkan SDK](#vulkan-sdk), then `python3 crates/gpu-hal/shaders/compile_shaders.py --compiler .tools/vk-sdk/usr/bin/glslangValidator --validator .tools/vk-sdk/usr/bin/spirv-val` (omit `--check`) |
| `tests/bench-suite/fixtures/ps1.chd`, `ps2.chd`, `trailing.chd` | Compressed-media tests without `chdman` | Stage the [CHD tools](#chd-tools-optional), then `python3 tests/bench-suite/media_fixtures.py --regenerate-chd .tools/chd-tools/usr/bin/chdman` |
| `tests/bench-suite/fixtures/gte/test-all.le32` | 1,150 GTE hardware vectors | `python3 tests/bench-suite/import_gte_vectors.py /path/to/ps1-tests/gte/test-all/tests.c`; pins are in the [fixture README](../tests/bench-suite/fixtures/gte/README.md) |
| `tests/bench-suite/upstream/libretro*.h` and `.sha256` | Pinned C ABI used by the probes | `python3 tests/bench-suite/upstream/refresh_libretro.py --refresh` (checks offline with `--check`) |

## System packages

A C compiler (`cc`) and `python3` are needed for `check`, `msrv` and `vulkan`. They are not needed for `release`, `diagnostic` or `bench`. Install stable Rust with rustup on either host:

```sh
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh   # stable Rust + rustup
```

**macOS:** `xcode-select --install` provides `cc` (Apple clang) and `dlopen`; any Python 3 on `PATH` works. The `vulkan` stage is not available (see [Vulkan SDK](#vulkan-sdk)).

**Linux (Debian/Ubuntu):**

```sh
sudo apt-get install build-essential python3 mesa-vulkan-drivers libvulkan1
```

Verified hosts:

- **macOS 27.2.1 on Apple M4 Pro (arm64):** stable Rust 1.100.1, staged Rust 1.88.0, Apple clang 21.0.0, Python 3.14.6. Stages `check`, `msrv` and `bench`; see the [verification receipt](session-handoff.md#verification-receipt).
- **Ubuntu 26.04.1 on x86_64 (earlier):** stable Rust 1.99.1, rustup 1.29.2, GCC 15.2.0, Python 3.14.4, `mesa-vulkan-drivers` 26.0.8-1ubuntu0.3 and `libvulkan1` 1.4.341.0-1. All stages, including `vulkan`.

## Staged prerequisites (`.tools/`)

These are kept out of the system and out of `target/`, so `clean.sh` without `--tools` does not delete them. Run each block from the workspace root.

### Rust 1.88 toolchain

```sh
RUSTUP_HOME="$PWD/.tools/rustup-msrv" rustup toolchain install 1.88.0 --profile minimal \
    --target aarch64-linux-android --target aarch64-apple-ios
```

This installs `cargo`, `rustc` and `rustdoc` for the host, plus both ARM64 standard libraries (about 0.75 GB on macOS arm64, 0.8 GB on x86_64 Linux). The `msrv` stage sets `RUSTUP_HOME` and `RUSTUP_TOOLCHAIN=1.88.0` only in its subshell. To use the toolchain by hand, run `export RUSTUP_HOME="$PWD/.tools/rustup-msrv"` and then `cargo +1.88.0 …`.

### Vulkan SDK

**Linux only.** The strict gate is defined against a conformant software ICD (Mesa llvmpipe) with the Khronos validation layer. On macOS the only ICD is MoltenVK, a Vulkan *portability* implementation: the loader hides it unless the instance enables `VK_KHR_portability_enumeration`, which the test frontend in `tests/bench-suite/vk_probe_device.h` does not request. Supporting it would change the C probe and the meaning of the gate (a real GPU rather than llvmpipe), so it needs agreement first. Until then, run this stage on a Linux host.

The headers, validation layer and shader tools are unpacked from Ubuntu packages without being installed. The loader and llvmpipe ICD come from the system packages above.

```sh
mkdir -p .tools/vk-sdk-packages && cd .tools/vk-sdk-packages
apt-get download glslang-tools libvulkan-dev spirv-tools vulkan-tools vulkan-validationlayers
for deb in *.deb; do dpkg-deb -x "$deb" ../vk-sdk; done
cd ../..
```

Previously verified packages were `glslang-tools` 16.2.0-2, `libvulkan-dev` 1.4.341.0-1, `spirv-tools` 2026.1-1, `vulkan-tools` 1.4.341.0+dfsg1-1 and `vulkan-validationlayers` 1.4.341.0-1. With these, the probes reported glslang 16.2.0, SPIRV-Tools 2026.1 and Khronos validation 1.4.341 on Mesa llvmpipe 26.0.8. Newer shader compilers can emit different bytes. If `compile_shaders.py --check` reports stale modules, compare the tool versions before replacing the checked-in SPIR-V. The `vulkan` stage exports:

```sh
sdk="$PWD/.tools/vk-sdk/usr"
export C_INCLUDE_PATH="$sdk/include" LD_LIBRARY_PATH="$sdk/lib/$(uname -m)-linux-gnu"
export VK_LAYER_PATH="$sdk/share/vulkan/explicit_layer.d" VK_DRIVER_FILES=/usr/share/vulkan/icd.d/lvp_icd.json
```

### CHD tools (optional)

These are only needed to regenerate the three CHD fixtures. Normal verification reads the checked-in files.

On macOS, `brew install rom-tools` provides `chdman` (MAME 0.289 at the time of writing); pass `$(command -v chdman)`. On Linux, unpack the packages without installing them:

```sh
mkdir -p .tools/chd-packages && cd .tools/chd-packages
apt-get download mame-tools libasound2t64 libasyncns0 libdecor-0-0 libflac14 libmp3lame0 \
    libmpg123-0t64 libogg0 libopus0 libpulse0 libsamplerate0 libsdl2-2.0-0 libsdl2-classic \
    libsndfile1 libutf8proc3 libvorbis0a libvorbisenc2 libxss1
for deb in *.deb; do dpkg-deb -x "$deb" ../chd-tools; done
cd ../..
lib="$PWD/.tools/chd-tools/usr/lib/$(uname -m)-linux-gnu"
export LD_LIBRARY_PATH="$lib:$lib/pulseaudio"   # libpulsecommon lives in pulseaudio/
.tools/chd-tools/usr/bin/chdman --help | head -n 1
```

MAME 0.289 generated the three-track fixture and reproduced the original MAME 0.285 single-track fixtures byte for byte. Alternatively, install `mame-tools` system-wide and pass `$(command -v chdman)`. A different `chdman` version can produce different compressed bytes; the media tests compare decoded sectors, so review any fixture diff before replacing the checked-in files.
