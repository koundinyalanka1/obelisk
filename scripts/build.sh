#!/bin/sh
set -eu

ROOT=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
cd "$ROOT"
TARGET_DIR=${CARGO_TARGET_DIR:-$ROOT/target}
DIST=$TARGET_DIR/dist
BUILD_DIR=$TARGET_DIR/package
ANDROID_API=${OBELISK_ANDROID_API:-21}
CORE=obelisk_psx_libretro
HOST_OS=$(uname -s)

EXPORTS='retro_api_version retro_cheat_reset retro_cheat_set retro_deinit
retro_get_memory_data retro_get_memory_size retro_get_region retro_get_system_av_info
retro_get_system_info retro_init retro_load_game retro_load_game_special retro_reset
retro_run retro_serialize retro_serialize_size retro_set_audio_sample
retro_set_audio_sample_batch retro_set_controller_port_device retro_set_environment
retro_set_input_poll retro_set_input_state retro_set_video_refresh retro_unload_game
retro_unserialize'

usage() {
    cat <<'EOF'
Usage: scripts/build.sh [command] [platforms...]

  release         Build the host core (default)
  prepare         Fetch dependencies and verify external test inputs
  diagnostic      Build the diagnostic core separately
  test            Run Rust tests across the supported rendering modes
  check           Check formatting and lint, run tests and C probes, build release
  docs            Generate the workspace API reference
  package         Build and validate named platforms (defaults to host)
  android         Run tests on an attached device or emulator
  ios-simulator   Run tests in an iOS Simulator
  vulkan          Run the Linux Vulkan validation probe
  cross           Type-check all supported targets
  bench           Run host microbenchmarks

Package targets: macos ios ios-simulator tvos android linux-x86_64 linux-aarch64
                 linux-armv7 windows-x86_64 windows-i686
Target groups:   apple linux windows

See docs/README.md#build-the-core for prerequisites and output locations.
EOF
}

say() { printf '\n==> %s\n' "$*"; }
die() { printf 'build.sh: %s\n' "$*" >&2; exit 2; }
have() { command -v "$1" >/dev/null 2>&1; }

# Upper-case triple with '-' and '.' replaced, as Cargo's environment keys use.
env_key() { printf '%s' "$1" | tr 'a-z.-' 'A-Z__'; }

# First available LLVM tool: explicit override, PATH, Xcode, NDK, rustup llvm-tools.
llvm_tool() {
    name=$1
    override=$(eval "printf '%s' \"\${OBELISK_$(env_key "$name"):-}\"")
    [ -n "$override" ] && { printf '%s' "$override"; return; }
    have "$name" && { command -v "$name"; return; }
    if have xcrun && xcrun --find "$name" >/dev/null 2>&1; then xcrun --find "$name"; return; fi
    if ndk=$(find_ndk 2>/dev/null); then
        for bin in "$ndk"/toolchains/llvm/prebuilt/*/bin/"$name"; do
            [ -x "$bin" ] && { printf '%s' "$bin"; return; }
        done
    fi
    for bin in "$(rustc --print sysroot)"/lib/rustlib/*/bin/"$name"; do
        [ -x "$bin" ] && { printf '%s' "$bin"; return; }
    done
    return 1
}

find_ndk() {
    for dir in "${ANDROID_NDK_HOME:-}" "${ANDROID_NDK_ROOT:-}" "${ANDROID_NDK:-}"; do
        [ -n "$dir" ] && [ -d "$dir/toolchains/llvm/prebuilt" ] && { printf '%s' "$dir"; return; }
    done
    for sdk in "${ANDROID_HOME:-}" "${ANDROID_SDK_ROOT:-}"; do
        [ -n "$sdk" ] && [ -d "$sdk/ndk" ] || continue
        latest=$(ls "$sdk/ndk" | sort -t. -k1,1n -k2,2n -k3,3n | tail -n 1)
        [ -n "$latest" ] && [ -d "$sdk/ndk/$latest/toolchains/llvm/prebuilt" ] &&
            { printf '%s' "$sdk/ndk/$latest"; return; }
    done
    return 1
}

# cargo build for one triple with packaging flags. Extra rustc flags follow the
# triple. Host paths are remapped so panic locations do not embed this machine.
cargo_build() {
    triple=$1; shift
    sep=$(printf '\037')
    flags="--remap-path-prefix=$ROOT=obelisk${sep}--remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=cargo"
    for flag in "$@"; do flags="$flags$sep$flag"; done
    builder=${BUILDER:-build}
    CARGO_ENCODED_RUSTFLAGS=$flags cargo $builder --profile dist --locked --offline -p obelisk-core-psx --lib \
        --target "${ZIG_TRIPLE:-$triple}" --target-dir "$BUILD_DIR"
}

built() {
    for name in "lib$CORE.dylib" "lib$CORE.so" "$CORE.dll"; do
        [ -f "$BUILD_DIR/$1/dist/$name" ] && { printf '%s' "$BUILD_DIR/$1/dist/$name"; return; }
    done
    die "no core library was produced for $1"
}

# Prints the exported symbol names of one file (one Mach-O slice when $3 is set).
exports_of() {
    nm=$(llvm_tool llvm-nm) || die "llvm-nm not found (install LLVM, Xcode or rustup component llvm-tools)"
    case $2 in
        macho) "$nm" -gU --defined-only -j --arch="$3" "$1" | sed 's/^_//' ;;
        elf) "$nm" -D --defined-only -j "$1" ;;
        pe)
            readobj=$(llvm_tool llvm-readobj) || die "llvm-readobj not found"
            "$readobj" --coff-exports "$1" | sed -n 's/^ *Name: //p'
            ;;
    esac
}

check_exports() {
    expected=$(printf '%s\n' $EXPORTS | sort)
    actual=$(exports_of "$@" | grep -v -e '^$' -e ':$' | sort -u)
    [ "$actual" = "$expected" ] || {
        printf 'expected:\n%s\nactual:\n%s\n' "$expected" "$actual" >&2
        die "$1${3:+ ($3)} does not export exactly the 25 retro_* entry points"
    }
}

verify() {
    file=$1 format=$2
    if [ "$format" = macho ]; then
        for arch in $(lipo -archs "$file"); do check_exports "$file" macho "$arch"; done
    else
        check_exports "$file" "$format"
    fi
    for path in "$ROOT" "$HOME"; do
        [ ${#path} -gt 1 ] || continue
        ! LC_ALL=C grep -a -q -F "$path" "$file" || die "$file embeds the host path $path"
    done
    case $format in
        macho)
            ids=$(otool -D "$file" | grep -v ':$' | sort -u)
            [ "$ids" = "@rpath/$(basename "$file")" ] || die "$file has install name '$ids'"
            ;;
        elf)
            readelf=$(llvm_tool llvm-readelf) || die "llvm-readelf not found"
            soname=$("$readelf" -dW "$file" | sed -n 's/.*(SONAME).*\[\(.*\)\]/\1/p')
            [ "$soname" = "$(basename "$file")" ] || die "$file has SONAME '$soname'"
            if [ "${3:-}" = android ]; then
                small=$("$readelf" -lW "$file" | awk '$1 == "LOAD" { print $NF }' | while read -r align; do
                    [ $((align)) -ge 16384 ] || printf '%s ' "$align"
                done)
                [ -z "$small" ] || die "$file has LOAD segments aligned below 16 KiB: $small"
            fi
            ;;
    esac
    printf '  %-48s %8s bytes  %s\n' "${file#"$DIST"/}" "$(wc -c <"$file" | tr -d ' ')" "$(file -b "$file" | head -n 1 | cut -d[ -f1 | cut -d, -f1-2)"
}

place() {
    mkdir -p "$(dirname "$2")"
    cp "$1" "$2"
}

apple_slice() {
    triple=$1 name=$2
    cargo_build "$triple" -C "link-arg=-Wl,-install_name,@rpath/$name" >&2
    built "$triple"
}

package_apple() {
    platform=$1
    [ "$HOST_OS" = Darwin ] && have xcrun || die "'$platform' needs macOS with Xcode"
    case $platform in
        macos)
            say "macOS universal (arm64 + x86_64)"
            arm=$(apple_slice aarch64-apple-darwin "$CORE.dylib")
            x86=$(apple_slice x86_64-apple-darwin "$CORE.dylib")
            mkdir -p "$DIST/macos"
            lipo -create "$arm" "$x86" -output "$DIST/macos/$CORE.dylib"
            verify "$DIST/macos/$CORE.dylib" macho
            ;;
        ios | ios-simulator | tvos)
            case $platform in
                ios) triple=aarch64-apple-ios name=${CORE}_ios.dylib ;;
                ios-simulator) triple=aarch64-apple-ios-sim name=${CORE}_ios.dylib ;;
                tvos) triple=aarch64-apple-tvos name=${CORE}_tvos.dylib ;;
            esac
            say "$platform ($triple)"
            place "$(apple_slice "$triple" "$name")" "$DIST/$platform/$name"
            verify "$DIST/$platform/$name" macho
            ;;
    esac
}

package_android() {
    ndk=$(find_ndk) || die "Android NDK not found: set ANDROID_NDK_HOME (see docs/README.md#platform-packages)"
    bin=$(ls -d "$ndk"/toolchains/llvm/prebuilt/*/bin | head -n 1)
    say "Android API $ANDROID_API ($ndk)"
    for abi in arm64-v8a armeabi-v7a x86_64 x86; do
        case $abi in
            arm64-v8a) triple=aarch64-linux-android clang=aarch64-linux-android ;;
            armeabi-v7a) triple=armv7-linux-androideabi clang=armv7a-linux-androideabi ;;
            x86_64) triple=x86_64-linux-android clang=x86_64-linux-android ;;
            x86) triple=i686-linux-android clang=i686-linux-android ;;
        esac
        linker=$bin/$clang$ANDROID_API-clang
        [ -x "$linker" ] || linker=$bin/$clang$ANDROID_API-clang.cmd
        [ -f "$linker" ] || die "NDK has no $clang$ANDROID_API-clang (unsupported OBELISK_ANDROID_API?)"
        name=${CORE}_android.so
        (
            export "CARGO_TARGET_$(env_key "$triple")_LINKER=$linker"
            cargo_build "$triple" -C link-arg=-Wl,-z,max-page-size=16384 -C "link-arg=-Wl,-soname,$name"
        )
        place "$(built "$triple")" "$DIST/android/$abi/$name"
        verify "$DIST/android/$abi/$name" elf android
    done
}

# Selects how to link a Linux or Windows triple from this host; prints nothing
# and exports BUILDER/ZIG_TRIPLE as needed.
choose_linker() {
    triple=$1 native=$2 mingw=${3:-}
    key=CARGO_TARGET_$(env_key "$triple")_LINKER
    if [ -n "$(eval "printf '%s' \"\${$key:-}\"")" ] || [ "$native" = yes ]; then
        return
    fi
    if [ -n "$mingw" ] && have "$mingw"; then
        export "$key=$mingw"
        return
    fi
    if have cargo-zigbuild && have zig; then
        BUILDER=zigbuild
        case $triple in *-linux-gnu*) ZIG_TRIPLE=$triple.2.17 ;; esac
        return
    fi
    die "no linker for $triple on $HOST_OS: set $key, build natively, or install zig + cargo-zigbuild (see docs/README.md#platform-packages)"
}

package_linux() {
    case $1 in
        linux-x86_64) triple=x86_64-unknown-linux-gnu arch=x86_64 ;;
        linux-aarch64) triple=aarch64-unknown-linux-gnu arch=aarch64 ;;
        linux-armv7) triple=armv7-unknown-linux-gnueabihf arch=armv7l ;;
    esac
    native=no
    [ "$HOST_OS" = Linux ] && [ "$(uname -m)" = "$arch" ] && native=yes
    say "$1 ($triple)"
    (
        BUILDER='' ZIG_TRIPLE=''
        choose_linker "$triple" "$native"
        cargo_build "$triple" -C "link-arg=-Wl,-soname,$CORE.so"
    )
    place "$(built "$triple")" "$DIST/$1/$CORE.so"
    verify "$DIST/$1/$CORE.so" elf
}

package_windows() {
    case $1 in
        windows-x86_64) triple=x86_64-pc-windows-gnu mingw=x86_64-w64-mingw32-gcc ;;
        windows-i686) triple=i686-pc-windows-gnu mingw=i686-w64-mingw32-gcc ;;
    esac
    native=no
    case $HOST_OS in MINGW* | MSYS* | CYGWIN*) native=yes ;; esac
    say "$1 ($triple)"
    (
        BUILDER='' ZIG_TRIPLE=''
        choose_linker "$triple" "$native" "$mingw"
        if [ "$BUILDER" = zigbuild ]; then
            # Zig's MinGW driver can auto-export every object in the DLL.
            # Use the same public ABI list that the package verifier checks.
            def="$BUILD_DIR/$triple.def"
            mkdir -p "$BUILD_DIR"
            printf '%s\n' EXPORTS $EXPORTS > "$def"
            cargo_build "$triple" -C "link-arg=$def"
        else
            cargo_build "$triple"
        fi
    )
    place "$(built "$triple")" "$DIST/$1/$CORE.dll"
    verify "$DIST/$1/$CORE.dll" pe
}

host_platform() {
    case $HOST_OS in
        Darwin) echo macos ;;
        Linux) echo "linux-$(uname -m | sed 's/^armv7.*/armv7/; s/^arm64$/aarch64/')" ;;
        MINGW* | MSYS* | CYGWIN*) echo windows-x86_64 ;;
        *) die "unknown host $HOST_OS; name a platform" ;;
    esac
}

package_platforms() {
    [ $# -gt 0 ] || set -- "$(host_platform)"
    platforms=
    for arg in "$@"; do
        case $arg in
            -h | --help | help) usage; exit 0 ;;
            apple) platforms="$platforms macos ios ios-simulator tvos" ;;
            linux) platforms="$platforms linux-x86_64 linux-aarch64 linux-armv7" ;;
            windows) platforms="$platforms windows-x86_64 windows-i686" ;;
            macos | ios | ios-simulator | tvos | android | linux-x86_64 | linux-aarch64 | linux-armv7 | \
                windows-x86_64 | windows-i686) platforms="$platforms $arg" ;;
            *) usage >&2; die "unknown platform '$arg'" ;;
        esac
    done

    for platform in $platforms; do
        case $platform in
            macos | ios | ios-simulator | tvos) package_apple "$platform" ;;
            android) package_android ;;
            linux-*) package_linux "$platform" ;;
            windows-*) package_windows "$platform" ;;
        esac
    done

    if have shasum; then sum='shasum -a 256'; elif have sha256sum; then sum=sha256sum; else sum=; fi
    if [ -n "$sum" ]; then
        (cd "$DIST" && find . -type f ! -name SHA256SUMS | sed 's#^\./##' | sort | xargs $sum >SHA256SUMS)
    fi
    say "Packaged:$platforms -> $DIST"
}

test_clocks() {
    say "Tests (default geometry timing)"
    cargo test --workspace --locked --offline
    say "Tests (fixed clock and immediate readback)"
    cargo test -p obelisk-core-psx -p gpu-hal --no-default-features --locked --offline
    say "Tests (exact GPU timing)"
    cargo test -p obelisk-core-psx -p gpu-hal --no-default-features --features gpu-timing --locked --offline
    say "Tests (all features)"
    cargo test --workspace --all-features --locked --offline
}

CROSS_TARGETS='aarch64-apple-darwin x86_64-apple-darwin aarch64-apple-ios aarch64-apple-ios-sim
aarch64-apple-tvos aarch64-linux-android armv7-linux-androideabi x86_64-linux-android
i686-linux-android x86_64-unknown-linux-gnu aarch64-unknown-linux-gnu
armv7-unknown-linux-gnueabihf x86_64-pc-windows-gnu i686-pc-windows-gnu
x86_64-pc-windows-msvc aarch64-pc-windows-msvc'

stage_cross() {
    have rustup || die "install rustup"
    installed=$(rustup target list --installed)
    missing=
    for triple in $CROSS_TARGETS; do
        printf '%s\n' "$installed" | grep -qx "$triple" || missing="$missing $triple"
    done
    [ -z "$missing" ] || die "missing Rust targets; run: rustup target add$missing"
    for triple in $CROSS_TARGETS; do
        say "Type-check workspace and tests for $triple"
        cargo check --release --workspace --all-targets --all-features --locked --offline --target "$triple" \
            --target-dir "${CARGO_TARGET_DIR:-$ROOT/target}/cross"
    done
}

stage_bench() {
    say "Serial host microbenchmarks"
    cargo test --release --locked --offline -p cpu-r3000a --test instruction_pairs -- --ignored --nocapture --test-threads=1
    cargo test --release --locked --offline -p obelisk-core-psx --lib -- --ignored --nocapture --test-threads=1
    cargo test --release --locked --offline -p audio-spu --lib -- --ignored --nocapture --test-threads=1
}

prepare_tests() {
    python3 tests/bench-suite/inputs.py vectors
    export OBELISK_GTE_VECTORS="$ROOT/target/test-inputs/test-all.le32"
}

release() {
    cargo build --release --locked --offline -p obelisk-core-psx --lib
}

command_name=${1:-release}
if [ "$#" -gt 0 ]; then shift; fi
case "$command_name" in
    -h|--help|help) usage; exit 0 ;;
    package) ;;
    release|prepare|diagnostic|check|test|docs|ios-simulator|android|vulkan|cross|bench)
        [ "$#" -eq 0 ] || die "unexpected argument $1" ;;
    *) usage >&2; die "unknown command $command_name" ;;
esac

export PYTHONDONTWRITEBYTECODE=1
have cargo || die "install stable Rust"
have python3 || die "install Python 3"
# Resolve dependencies once per clean tree. All subsequent stages use that graph.
if [ -f Cargo.lock ]; then cargo fetch --locked; else cargo fetch; fi
case "$command_name" in
    release) release ;;
    prepare) python3 tests/bench-suite/inputs.py all ;;
    diagnostic)
        cargo build --release --locked --offline -p obelisk-core-psx --features diagnostic \
            --target-dir "$TARGET_DIR/diagnostic" ;;
    docs) cargo doc --locked --offline --workspace --all-features --no-deps ;;
    test) prepare_tests; test_clocks ;;
    check)
        have chdman || die "install chdman for the media probes"
        prepare_tests
        cargo fmt --all -- --check
        cargo clippy --workspace --all-targets --all-features --locked --offline -- -D warnings
        cargo clippy --release -p obelisk-core-psx --tests --all-features --locked --offline -- -D warnings
        test_clocks
        python3 tests/bench-suite/check_core.py
        release ;;
    android|ios-simulator)
        prepare_tests
        python3 tests/bench-suite/check_device.py "$command_name" ;;
    vulkan)
        [ "$HOST_OS" = Linux ] || die "Vulkan validation requires Linux"
        python3 tests/bench-suite/check_vulkan.py --require-local ;;
    cross) prepare_tests; stage_cross ;;
    bench) stage_bench ;;
    package) package_platforms "$@" ;;
esac
