#!/bin/sh
# Keep cleanup local to this checkout even if Cargo uses a shared target directory.
set -eu
ROOT=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
cd "$ROOT"
[ -f Cargo.toml ] && [ -f crates/obelisk-core-psx/Cargo.toml ] || exit 1
case ${1:-} in
    --dry-run|-n) dry=true ;;
    --help|-h) echo "Usage: scripts/clean.sh [--dry-run]"; exit 0 ;;
    '') dry=false ;;
    *) echo "Usage: scripts/clean.sh [--dry-run]" >&2; exit 2 ;;
esac
[ "$#" -le 1 ] || exit 2

if [ -L target ]; then
    echo "Refusing to clean a symlinked target directory" >&2
    exit 1
fi
if [ -d target ]; then
    # A probe, package or preparation step may create target before Cargo
    # writes its cache tag. Restrict cleanup to the local build directory.
    if "$dry"; then
        echo "target/"
    else
        find ./target -xdev -depth -delete
    fi
fi
if [ -f Cargo.lock ]; then
    if "$dry"; then echo "Cargo.lock"; else unlink Cargo.lock; fi
fi
if "$dry"; then
    find crates tests -type d -name __pycache__ -print
else
    find crates tests -type f -path '*/__pycache__/*.py[co]' -delete
    find crates tests -type d -name __pycache__ -empty -delete
fi
