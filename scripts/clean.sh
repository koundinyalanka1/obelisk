#!/bin/sh
# Remove everything this repository can regenerate locally.
#
# Removed by default: Cargo output (target/), the editor virtualenv (.venv/),
# Python bytecode caches, and leftover shader-compiler scratch directories.
# --tools also removes staged prerequisites (.tools/), which must be downloaded
# again; see docs/building.md.
#
# Never removed: vendor/ and Cargo.lock (offline builds), checked-in SPIR-V,
# CHD and GTE fixtures, and pinned Libretro headers. These are generated
# inputs kept in source control so that builds need no network, Python,
# shader compiler or chdman. docs/building.md explains how to regenerate them.
set -eu

ROOT=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
cd "$ROOT"
TOOLS=${OBELISK_TOOLS:-$ROOT/.tools}
dry=false
tools=false

for arg in "$@"; do
    case $arg in
        --tools) tools=true ;;
        -n | --dry-run) dry=true ;;
        -h | --help)
            echo "Usage: scripts/clean.sh [--tools] [--dry-run]"
            exit 0
            ;;
        *) echo "clean.sh: unknown option '$arg'" >&2; exit 2 ;;
    esac
done

remove() {
    [ -e "$1" ] || [ -L "$1" ] || return 0
    if $dry; then
        echo "would remove $1"
    else
        echo "removing $1"
        rm -rf -- "$1"
    fi
}

remove target
remove .venv
$tools && remove "$TOOLS"

# Python caches and interrupted shader-check scratch output in first-party trees.
find . \( -path ./vendor -o -path ./.git -o -path ./target -o -path ./.venv -o -path ./.tools \) -prune -o \
    \( -type d \( -name __pycache__ -o -name .pytest_cache \) -print \) |
    while IFS= read -r path; do remove "$path"; done
find . \( -path ./vendor -o -path ./.git -o -path ./target -o -path ./.venv -o -path ./.tools \) -prune -o \
    \( -type f -name '*.py[co]' -print \) |
    while IFS= read -r path; do remove "$path"; done
find crates/gpu-hal/shaders -mindepth 1 -maxdepth 1 -type d -name 'tmp*' |
    while IFS= read -r path; do remove "$path"; done

$tools || [ ! -d "$TOOLS" ] || echo "kept $TOOLS (staged prerequisites; pass --tools to remove)"
