#!/bin/sh
# Build and verify the Obelisk Libretro core from a native macOS or Linux shell.
# Production builds use only Cargo and the vendored crates; Python, a C compiler
# and the staged tools in .tools/ are needed only by the verification stages.
# See docs/building.md for stage details and prerequisite setup.
set -eu

ROOT=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
cd "$ROOT"
TOOLS=${OBELISK_TOOLS:-$ROOT/.tools}
MSRV=1.88.0
case $(uname -s) in
    Darwin) DYLIB=dylib ;;
    *) DYLIB=so ;;
esac

usage() {
    cat <<EOF
Usage: scripts/build.sh [STAGE...]

Stages (default: release):
  release     Default core: target/release/libobelisk_psx_libretro.$DYLIB
  diagnostic  Diagnostic core (Vulkan probe build): target/diagnostic/release/
  check       Portable gate: fmt, Clippy (debug + release), default and
              all-feature tests, C release probes, release build
  msrv        Rust $MSRV tests, C release probes, ARM64 Android/iOS checks
              (needs .tools/rustup-msrv)
  vulkan      Strict headless Vulkan probe and SPIR-V byte check
              (Linux only; needs .tools/vk-sdk and a Mesa lavapipe ICD)
  bench       Serial release microbenchmarks (host time only)
  all         check msrv bench vulkan (vulkan last: it needs Linux)

Platform stages (see docs/building.md#platform-packages):
  package     Libretro-named host core in target/dist/ (scripts/package.sh;
              run that script directly for other platforms)
  cross       Type-check the workspace and its tests for every supported
              target triple, including 32-bit Android, Linux and Windows
  ios-simulator  Rust tests and C release probes inside an iOS Simulator
  android     Rust tests and C release probes on an Android device or
              emulator over adb (choose one with ANDROID_SERIAL)

Environment: OBELISK_TOOLS (default .tools), CARGO_TARGET_DIR, VK_DRIVER_FILES,
ANDROID_SERIAL, ANDROID_NDK_HOME, OBELISK_ANDROID_API.
EOF
}

say() { printf '\n==> %s\n' "$*"; }
die() { printf 'build.sh: %s\n' "$*" >&2; exit 2; }

need() {
    for tool in "$@"; do
        command -v "$tool" >/dev/null 2>&1 || die "missing '$tool' on PATH (see docs/building.md)"
    done
}

# The C probes dlopen() the core, so they need a native macOS or Linux host.
posix_host() {
    case $(uname -s) in
        Darwin | Linux) ;;
        *) die "stage '$1' needs a native macOS or Linux host" ;;
    esac
}

# The strict Vulkan gate is defined against a conformant software ICD on Linux.
# MoltenVK (macOS) is a portability implementation that the test frontend does
# not enumerate; see docs/building.md#vulkan-sdk.
linux_only() {
    [ "$(uname -s)" = Linux ] || die "stage '$1' needs a native Linux host (see docs/building.md#vulkan-sdk)"
}

stage_release() {
    say "Release core (default features)"
    cargo build --release --locked --offline -p obelisk-core-psx
    echo "Artifact: ${CARGO_TARGET_DIR:-$ROOT/target}/release/"
}

stage_diagnostic() {
    say "Release core (diagnostic feature, separate target directory)"
    cargo build --release --locked --offline -p obelisk-core-psx --features diagnostic \
        --target-dir "${CARGO_TARGET_DIR:-$ROOT/target}/diagnostic"
    echo "Artifact: ${CARGO_TARGET_DIR:-$ROOT/target}/diagnostic/release/"
}

stage_check() {
    posix_host check
    need python3 cc
    say "Formatting"
    cargo fmt --all -- --check
    say "Clippy (workspace, all targets and features)"
    cargo clippy --workspace --all-targets --all-features --locked --offline -- -D warnings
    say "Clippy (release-only PS1 benchmark modules)"
    cargo clippy --release -p obelisk-core-psx --tests --all-features --locked --offline -- -D warnings
    say "Tests (default features)"
    cargo test --workspace --locked --offline
    say "Tests (all features)"
    cargo test --workspace --all-features --locked --offline
    # The geometry clock selects issued draws when both optional clocks are built.
    # Exercise the exact GPU receipt and DMA lookahead independently, too.
    say "Tests (exact GPU timing)"
    cargo test -p obelisk-core-psx -p gpu-hal --features gpu-timing --locked --offline
    say "C release-library probes (default, diagnostic and synthetic firmware)"
    python3 tests/bench-suite/check_core.py
    stage_release
}

msrv_home() {
    home=$TOOLS/rustup-msrv
    ls "$home"/toolchains/"$MSRV"-* >/dev/null 2>&1 ||
        die "Rust $MSRV is not staged in $home (see docs/building.md#rust-188-toolchain)"
    echo "$home"
}

stage_msrv() {
    posix_host msrv
    need rustup python3 cc
    home=$(msrv_home)
    say "Rust $MSRV compatibility (RUSTUP_HOME=$home)"
    (
        export RUSTUP_HOME="$home" RUSTUP_TOOLCHAIN="$MSRV"
        export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT/target}/msrv"
        cargo --version
        cargo test --workspace --all-features --locked --offline
        python3 tests/bench-suite/check_core.py
        for triple in aarch64-linux-android aarch64-apple-ios; do
            cargo check --locked --offline -p obelisk-core-psx --all-features --target "$triple"
        done
    )
}

stage_vulkan() {
    linux_only vulkan
    need python3 cc
    sdk=$TOOLS/vk-sdk/usr
    [ -x "$sdk/bin/glslangValidator" ] && [ -f "$sdk/share/vulkan/explicit_layer.d/VkLayer_khronos_validation.json" ] ||
        die "Vulkan SDK is not staged in $sdk (see docs/building.md#vulkan-sdk)"
    drivers=${VK_DRIVER_FILES:-/usr/share/vulkan/icd.d/lvp_icd.json}
    [ -f "${drivers%%:*}" ] || die "Vulkan ICD $drivers not found (install mesa-vulkan-drivers or set VK_DRIVER_FILES)"
    (
        export C_INCLUDE_PATH="$sdk/include${C_INCLUDE_PATH:+:$C_INCLUDE_PATH}"
        export LD_LIBRARY_PATH="$sdk/lib/$(uname -m)-linux-gnu${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
        export VK_LAYER_PATH="$sdk/share/vulkan/explicit_layer.d" VK_DRIVER_FILES="$drivers"
        say "Strict headless Vulkan probe ($drivers)"
        python3 tests/bench-suite/check_vulkan.py --require-local
        say "Checked-in SPIR-V matches regenerated bytes"
        python3 crates/gpu-hal/shaders/compile_shaders.py \
            --compiler "$sdk/bin/glslangValidator" --validator "$sdk/bin/spirv-val" --check
    )
}

# Every triple a release is packaged for. Type-checking needs only each
# target's Rust standard library, not its linker or SDK.
CROSS_TARGETS='aarch64-apple-darwin x86_64-apple-darwin aarch64-apple-ios aarch64-apple-ios-sim
aarch64-apple-tvos aarch64-linux-android armv7-linux-androideabi x86_64-linux-android
i686-linux-android x86_64-unknown-linux-gnu aarch64-unknown-linux-gnu
armv7-unknown-linux-gnueabihf x86_64-pc-windows-gnu i686-pc-windows-gnu
x86_64-pc-windows-msvc aarch64-pc-windows-msvc'

stage_package() {
    say "Libretro-named host package"
    scripts/package.sh
}

stage_cross() {
    need rustup
    installed=$(rustup target list --installed)
    missing=
    for triple in $CROSS_TARGETS; do
        printf '%s\n' "$installed" | grep -qx "$triple" || missing="$missing $triple"
    done
    [ -z "$missing" ] || die "missing Rust targets; run: rustup target add$missing"
    for triple in $CROSS_TARGETS; do
        say "Type-check workspace and tests for $triple"
        cargo check --workspace --all-targets --all-features --locked --offline --target "$triple" \
            --target-dir "${CARGO_TARGET_DIR:-$ROOT/target}/cross"
    done
}

stage_ios_simulator() {
    need python3 xcrun
    say "Rust tests and C release probes in an iOS Simulator"
    python3 tests/bench-suite/check_device.py ios-simulator
}

stage_android() {
    need python3
    say "Rust tests and C release probes on an Android device or emulator"
    python3 tests/bench-suite/check_device.py android
}

stage_bench() {
    say "Serial release microbenchmarks (host time only; not game or mobile speed)"
    cargo test --release --locked --offline -p cpu-r3000a --test instruction_pairs -- --ignored --nocapture --test-threads=1
    cargo test --release --locked --offline -p obelisk-core-psx --lib -- --ignored --nocapture --test-threads=1
    cargo test --release --locked --offline -p audio-spu --lib -- --ignored --nocapture --test-threads=1
}

[ $# -gt 0 ] || set -- release
for stage in "$@"; do
    case $stage in
        release | diagnostic | check | msrv | vulkan | bench | package | cross | ios-simulator | android) ;;
        all) ;;
        -h | --help | help) usage; exit 0 ;;
        *) usage >&2; die "unknown stage '$stage'" ;;
    esac
done

need cargo
for stage in "$@"; do
    case $stage in
        all) stage_check; stage_msrv; stage_bench; stage_vulkan ;;
        ios-simulator) stage_ios_simulator ;;
        *) "stage_$stage" ;;
    esac
done
say "Done: $*"
