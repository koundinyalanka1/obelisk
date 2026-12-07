import argparse
import difflib
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile


def main():
    parser = argparse.ArgumentParser(
        description="Check diagnostic Vulkan frames on a named Linux Vulkan device, not mobile performance.",
        epilog="Inherit C_INCLUDE_PATH, VK_DRIVER_FILES (or VK_ICD_FILENAMES), VK_LAYER_PATH and LD_LIBRARY_PATH from the shell.",
    )
    parser.add_argument("--device-index", type=int, default=0, help="physical device enumeration index (default: 0)")
    parser.add_argument("--require-local", "--strict-local", action="store_true",
                        help="fail if the selected device cannot exercise the positive local-read tier")
    args = parser.parse_args()
    if sys.platform != "linux":
        # The gate needs a conformant (non-portability) ICD such as Mesa lavapipe.
        # MoltenVK on macOS needs portability enumeration, which this frontend lacks.
        raise SystemExit("Run check_vulkan.py natively on Linux with a Vulkan loader, ICD and validation layer.")
    if not 0 <= args.device_index <= 0xffffffff:
        parser.error("--device-index must be an unsigned 32-bit index")
    for tool in ("cc", "cargo"):
        if not shutil.which(tool):
            raise SystemExit(f"Missing mandatory tool: {tool} (not on PATH)")

    sys.dont_write_bytecode = True
    from check_core import SUITE, build_core, run

    run([sys.executable, SUITE / "upstream" / "refresh_libretro.py", "--check"])
    with tempfile.TemporaryDirectory(prefix="obelisk-vulkan-check-") as temp:
        work = Path(temp).resolve()
        target = work / "diagnostic"
        probe = work / "vulkan_probe"
        try:
            run(["cc", "-std=gnu11", "-O2", "-Wall", "-Wextra", "-Werror", "-I", SUITE / "upstream",
                 SUITE / "vulkan_probe.c", "-o", probe, "-pthread", "-ldl", "-l:libvulkan.so.1"])
        except subprocess.CalledProcessError as error:
            raise SystemExit("C frontend build failed (see compiler output); need standard Vulkan-Headers with "
                             "VK_KHR_dynamic_rendering_local_read (C_INCLUDE_PATH) and the Linux libvulkan.so.1 loader.") from error
        c = run([probe, "--layout"], capture=True)
        rust = run(["cargo", "run", "--locked", "--offline", "-q", "-p", "obelisk-abi", "--features", "vulkan",
                    "--example", "vulkan_layout", "--target-dir", target], capture=True)
        if c != rust or len(c.splitlines()) != 8:
            diff = difflib.unified_diff(c.splitlines(True), rust.splitlines(True), "upstream C", "Rust")
            raise SystemExit("Expected eight matching Vulkan ABI layout rows:\n" + "".join(diff))
        print("Pinned C and Rust Vulkan layouts match:\n" + c, end="", flush=True)
        library = build_core(target, "diagnostic")
        try:
            run([probe, library, str(args.device_index)], timeout=180)
        except subprocess.CalledProcessError as error:
            if error.returncode != 77:
                raise
            if args.require_local:
                raise SystemExit("T1/local UNTESTED; --require-local requires a successful real local-read frame.") from None
            print("Mandatory checks passed; T1/local remains UNTESTED (probe status 77).", flush=True)
        print("Headless Linux correctness only; no physical mobile pacing or tile-residency claim.", flush=True)


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        raise SystemExit(str(error)) from None
