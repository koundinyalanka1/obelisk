#!/bin/sh
set -eu
cd "$(dirname "$0")/../.."
out=${CARGO_TARGET_DIR:-target}/ps2-examples
mkdir -p "$out"
if [ -z "${ZIG:-}" ] && [ -x target/ps2-cross-tools/ziglang/zig ]; then
    ZIG=target/ps2-cross-tools/ziglang/zig
fi
zig=${ZIG:-zig}
command -v "$zig" >/dev/null || { echo 'Set ZIG to the Zig 0.14.1 executable' >&2; exit 1; }

# No libc, dynamic linker, small-data base or floating-point ABI.
compile() {
    "$zig" cc -target mipsel-freestanding -mcpu=mips2+noabicalls -G0 -msoft-float -mno-abicalls \
        -ffreestanding -fno-builtin -fno-pic -fno-stack-protector -fno-unwind-tables \
        -g0 -Wall -Wextra -Werror -c "$@"
}
compile -O2 examples/ps2/afterglow.c -o "$out/afterglow.o"
"$zig" ld.lld -m elf32ltsmip -T examples/ps2/ee.ld -z max-page-size=4096 \
    -s "$out/afterglow.o" -o "$out/afterglow.elf"
if [ "${1:-}" = --disc ]; then
    compile -Os examples/ps2/loader.c -o "$out/loader.o"
    compile examples/ps2/reset.S -o "$out/reset.o"
    "$zig" ld.lld -m elf32ltsmip -T examples/ps2/rom.ld --oformat binary \
        "$out/reset.o" "$out/loader.o" -o "$out/reset.bin"
    PYTHONPATH=tests/bench-suite python3 -B examples/ps2/disc.py "$out"
fi
