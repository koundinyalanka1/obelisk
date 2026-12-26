"""Compile the GPU programs into Cargo's output directory."""
import argparse
import json
import math
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parent
TARGET = "vulkan1.1"
KERNELS = (
    "raster", "fill", "copy", "draw", "timing_serial", "timing_bin",
    "timing_prefix", "timing_resolve", "timing_shade", "geometry_serial",
    "geometry_bin", "geometry_prefix", "geometry_prefix_shuffle", "geometry_shade",
    "scanout", "gs_bin", "gs_upload", "gs_draw", "gs_scanout",
)
DIAGNOSTICS = (
    ("generate.comp", "generate.comp", ()),
    ("fullscreen.vert", "fullscreen.vert", ()),
    ("swap.frag", "swap.frag", ()),
    ("feedback.frag", "feedback_input.frag", ()),
    ("feedback.frag", "feedback_copy.frag", ("FROM_COPY",)),
)


def tool(name):
    command = shutil.which(name)
    if command:
        return command
    for var in ("VULKAN_SDK", "ANDROID_NDK_HOME", "ANDROID_NDK_ROOT", "ANDROID_NDK",
                "ANDROID_HOME", "ANDROID_SDK_ROOT"):
        if not os.getenv(var):
            continue
        base = Path(os.environ[var])
        for sub in ("bin", "shader-tools/*", "ndk/*/shader-tools/*"):
            for candidate in sorted(base.glob(f"{sub}/{name}"), reverse=True):
                if candidate.is_file() and os.access(candidate, os.X_OK):
                    return str(candidate)
    raise SystemExit(f"Missing {name}. See docs/README.md#build-the-core for shader tools.")


def check_layout(cross, spv):
    # Some Adreno drivers wrap static storage block offsets at 64 KiB.
    # Indexing a buffer through an array can still use its full length.
    layout = json.loads(subprocess.check_output([cross, spv, "--reflect"]))
    for block in layout.get("ssbos", []):
        for member in layout["types"][block["type"]]["members"]:
            if member["offset"] >= 65536:
                raise ValueError(f"{spv.name} binding {block['binding']} has a member "
                                 f"at byte {member['offset']}, bind that region separately")
    # Vulkan guarantees 128 invocations per workgroup. A backend may raise a
    # size that is a specialization constant, but the default must always fit.
    entry = layout["entryPoints"][0]
    defaults = {c["id"]: c["default_value"] for c in layout.get("specialization_constants", [])}
    lanes = math.prod(
        defaults[size] if constant else size
        for size, constant in zip(entry["workgroup_size"],
                                  entry["workgroup_size_is_spec_constant_id"]))
    if lanes > 128:
        raise ValueError(f"{spv.name} defaults to {lanes} invocations per workgroup")


def compile_program(compiler, validator, source, dest, defines, stage=None):
    options = ["-O", f"-fshader-stage={stage}"] if stage else []
    options.extend(f"-D{symbol}=1" for symbol in defines)
    subprocess.run([compiler, f"--target-env={TARGET}", *options, ROOT / source, "-o", dest], check=True)
    subprocess.run([validator, "--target-env", TARGET, dest], check=True)


def symbols(kernel):
    if kernel in ("fill", "copy", "draw"):
        return ["PARALLEL_" + kernel.upper()]
    if kernel.startswith("timing_"):
        return [kernel.upper()]
    if kernel.startswith("geometry_"):
        flags = ["GEOMETRY_TIMING", "TIMING_" + kernel.split("_")[1].upper()]
        if kernel.endswith("_shuffle"):
            flags.append("PREFIX_SHUFFLE")
        return flags
    return []


def translate(cross, spv, kernel, stage, out, ios=True):
    # Only the shuffle variant needs Metal 2.2 SIMD-group functions.
    options = ["--msl-version", "20100"]
    if kernel.endswith("_shuffle"):
        options = (["--msl-ios", "--msl-ios-use-simdgroup-functions", "--msl-version", "20200"]
                   if ios else ["--msl-version", "20200"])
    entry = "ps1_" + kernel.replace("geometry_", "timing_").removesuffix("_shuffle")
    if kernel.startswith("gs_"):
        entry = "ps2_" + kernel
    program = subprocess.check_output([cross, spv, "--msl", "--msl-decoration-binding",
                                       *options, "--rename-entry-point", "main", entry, stage])
    (out / f"{kernel}.metal").write_bytes(program)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("out", type=Path)
    parser.add_argument("--vulkan", action="store_true")
    parser.add_argument("--metal", action="store_true")
    parser.add_argument("--macos", action="store_true")
    parser.add_argument("--diagnostic", action="store_true")
    args = parser.parse_args()
    compiler, validator, cross = map(tool, ("glslc", "spirv-val", "spirv-cross"))
    if args.diagnostic:
        for source, name, defines in DIAGNOSTICS:
            compile_program(compiler, validator, source, args.out / (name + ".spv"), defines)
    with tempfile.TemporaryDirectory(dir=args.out) as temp:
        for kernel in KERNELS:
            source = "ps1_scanout.comp" if kernel == "scanout" else "ps1_raster.comp"
            if kernel.startswith("gs_"):
                source = f"ps2_{kernel}.comp"
            flags = symbols(kernel)
            if args.vulkan:
                prefix = "ps2" if kernel.startswith("gs_") else "ps1"
                spv = args.out / f"{prefix}_{kernel}.comp.spv"
                # Vulkan packs dispatch data into a single storage buffer.
                shared = kernel == "draw" or kernel.startswith("geometry_")
                vk_flags = flags + ["SHARED_BATCH"] if shared else flags
                compile_program(compiler, validator, source, spv, vk_flags, "comp")
                check_layout(cross, spv)
            if args.metal:
                spv = Path(temp, f"{kernel}.spv")
                if kernel in ("scanout", "gs_scanout"):
                    compile_program(compiler, validator, source, spv, ["METAL_FRAGMENT"], "frag")
                    translate(cross, spv, kernel, "frag", args.out, not args.macos)
                    kernel, flags = kernel + "_pair", ["METAL_PAIR"]
                if kernel in ("gs_bin", "gs_upload", "gs_draw"):
                    flags = flags + ["METAL_GS"]
                compile_program(compiler, validator, source, spv, flags, "comp")
                check_layout(cross, spv)
                translate(cross, spv, kernel, "comp", args.out, not args.macos)


if __name__ == "__main__":
    main()
