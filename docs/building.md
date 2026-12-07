# Building, verification and regenerating artifacts

Everything under `target/`, `.tools/` and `.venv/` can be regenerated and is not source. The production core needs only Cargo plus the vendored crates; it does not need network access, Python, a C compiler, a Vulkan SDK or `chdman`.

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
| `check` | fmt, workspace Clippy (all targets/features), release Clippy for `ps1-core`, default and all-feature tests, `check_core.py` C probes, then `release` | `cargo`, `python3`, `cc` |
| `msrv` | Rust 1.88.0: all-feature tests, `check_core.py`, ARM64 Android and iOS `cargo check` into `target/msrv` | [`.tools/rustup-msrv`](#rust-188-toolchain) |
| `vulkan` | `check_vulkan.py --require-local` and `compile_shaders.py --check` | **Linux only**: [`.tools/vk-sdk`](#vulkan-sdk), Mesa llvmpipe ICD |
| `bench` | Serial release microbenchmarks (`--ignored --test-threads=1`) | `cargo` |
| `all` | `check msrv bench vulkan` | All of the above; on macOS it stops at `vulkan` after the other three stages |

A stage stops with a pointer to this page if a prerequisite is missing. It never falls back to another toolchain or driver. All Cargo calls use `--locked --offline`. `OBELISK_TOOLS` relocates `.tools/`, `CARGO_TARGET_DIR` relocates Cargo output, and `VK_DRIVER_FILES` selects a different ICD.

These are host checks. They do not satisfy the 0D physical-device gate, and host microbenchmarks are not game or mobile speed (see [AGENTS.md](../AGENTS.md)).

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
| `tests/bench-suite/fixtures/ps1.chd`, `ps2.chd` | Compressed-media tests without `chdman` | Stage the [CHD tools](#chd-tools-optional), then `python3 tests/bench-suite/media_fixtures.py --regenerate-chd .tools/chd-tools/usr/bin/chdman` |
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

These are only needed to regenerate the two CHD fixtures. Normal verification reads the checked-in files.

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

The fixtures were last regenerated with `mame-tools` 0.285+dfsg1-1 (MAME 0.285). Alternatively, install `mame-tools` system-wide and pass `$(command -v chdman)`. A different `chdman` version can produce different compressed bytes; the media tests compare decoded sectors, so review any fixture diff before replacing the checked-in files.
