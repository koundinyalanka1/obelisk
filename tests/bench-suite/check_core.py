import difflib
import json
import os
from pathlib import Path
import shlex
import subprocess
import sys
import tempfile

from inputs import prepare_headers


SUITE = Path(__file__).resolve().parent
ROOT = SUITE.parent.parent
# The C probes load the core with dlopen(); Cargo names the cdylib per host.
LIBRARY_SUFFIX = {"darwin": ".dylib", "linux": ".so"}.get(sys.platform)
LIBRARY = f"libobelisk_psx_libretro{LIBRARY_SUFFIX}"
# glibc before 2.34 keeps dlopen() in libdl; macOS has it in libSystem.
DL_LIBS = ["-ldl"] if sys.platform == "linux" else []


def require_posix_host(script):
    if LIBRARY_SUFFIX is None:
        raise SystemExit(f"Run {script} natively on macOS or Linux (found {sys.platform}).")


def run(args, *, cwd=ROOT, capture=False, timeout=None, env=None):
    print("+", shlex.join(map(str, args)), file=sys.stderr, flush=True)
    return subprocess.run(
        args, cwd=cwd, check=True, text=True, timeout=timeout,
        stdout=subprocess.PIPE if capture else None,
        env=None if env is None else {**os.environ, **env},
    ).stdout


def check_layout(probe, target, env=None):
    c = run([probe, "--layout"], capture=True, env=env)
    rust = run([
        "cargo", "run", "--locked", "--offline", "-q", "-p", "obelisk-abi",
        "--example", "abi_layout", "--target-dir", target,
    ], capture=True)
    if len(c.splitlines()) != 19 or c != rust:
        delta = difflib.unified_diff(c.splitlines(True), rust.splitlines(True), "C", "Rust")
        raise SystemExit("Expected fifteen matching ABI layouts and the device, environment and memory constants:\n" + "".join(delta))
    print("C and Rust layouts match:\n" + c, end="", flush=True)


def build_core(target, mode, *, triple=None, library=None, env=None):
    """Builds the release core into `target`, optionally for another target triple."""
    library = library or LIBRARY
    features = ["--features", mode] if mode != "default" else []
    if mode == "fixed-clock":
        features = ["--no-default-features"]
    cross = ["--target", triple] if triple else []
    output = run([
        "cargo", "build", "--release", "--locked", "--offline", "-p", "obelisk-core-psx", "--lib",
        "--target-dir", target, "--message-format=json-render-diagnostics", *cross, *features,
    ], capture=True, env=env)
    libraries = []
    for line in output.splitlines():
        message = json.loads(line)
        if message["reason"] == "compiler-artifact" and "cdylib" in message["target"]["crate_types"]:
            libraries.extend(Path(f).resolve() for f in message["filenames"] if Path(f).name == library)
    if len(libraries) != 1 or target not in libraries[0].parents or not libraries[0].is_file():
        raise SystemExit(f"Expected one {library} under {target}, got {libraries}")
    return libraries[0]


def prepare_media(work, target):
    sys.dont_write_bytecode = True
    import firmware_fixtures
    import media_fixtures
    import ps1_fixtures
    import ps2_fixtures

    ps2_fixtures.make(work)

    firmware_fixtures.make_firmware(work)
    media_fixtures.make_images(work)
    run([
        "cargo", "run", "--locked", "--offline", "-q", "-p", "obelisk-media",
        "--example", "verify_media", "--target-dir", target, "--", work,
    ])
    ps1_fixtures.make_exes(work)
    (work / "unsupported.iso").write_bytes(b"Not a PlayStation disc.\n")
    iso = (work / "ps1.iso").read_bytes()
    (work / "phase1a-disc.exe").write_bytes(iso)
    (work / "probe-truncated.iso").write_bytes(iso[:16 * 2048 + 7])
    if iso.count(b"PS-X EXE") != 1:
        raise ValueError("Expected a unique executable header in ps1.iso")
    (work / "probe-wrong-exe.iso").write_bytes(iso.replace(b"PS-X EXE", b"NOT-EXEC"))
    ps2 = bytearray((work / "ps2.iso").read_bytes())
    media_fixtures.make_sparse_dvd(work / "probe-large.iso", ps2)
    machine = ps2.index(b"\x7fELF") + 18
    if ps2[machine:machine + 2] != b"\x08\x00":
        raise ValueError("Expected a MIPS ELF in ps2.iso")
    ps2[machine:machine + 2] = b"\x03\x00"
    (work / "probe-x86-elf.iso").write_bytes(ps2)
    with (work / "ps1.chd").open("rb") as chd:
        (work / "probe-truncated.chd").write_bytes(chd.read(32))
    (work / "probe-bad.cue").write_text(
        'FILE "ps1.bin" BINARY\n  TRACK 01 MODE2/2352\n    INDEX 01 00:xx:00\n', encoding="ascii",
    )
    (work / "probe-missing-track.cue").write_text(
        'FILE "probe-absent.bin" BINARY\n  TRACK 01 MODE2/2352\n    INDEX 01 00:00:00\n', encoding="ascii",
    )


def vulkan_probe(build):
    flags = ["-DOBELISK_VULKAN_PROBE", "-I", prepare_headers(), SUITE / "ps1_vulkan_probe.c"]
    env = {}
    sdk = os.environ.get("VULKAN_SDK")
    if sdk:
        flags += ["-I", Path(sdk, "include"), "-L", Path(sdk, "lib"), f"-Wl,-rpath,{sdk}/lib"]
    elif sys.platform == "darwin":
        # Android Studio ships a headless host loader and SwiftShader. The NDK
        # provides Vulkan headers; keep its other system headers after Apple's.
        android = Path(os.environ.get("ANDROID_HOME", Path.home() / "Library/Android/sdk"))
        includes = sorted(android.glob("ndk/*/toolchains/llvm/prebuilt/*/sysroot/usr/include/vulkan/vulkan.h"))
        lib = android / "emulator/lib64/vulkan"
        if not includes or not (lib / "libvulkan.dylib").is_file():
            raise SystemExit("The release probe needs VULKAN_SDK or the Android Studio emulator and NDK.")
        (build / "libvulkan.1.dylib").symlink_to(lib / "libvulkan.dylib")
        flags += ["-idirafter", includes[-1].parents[1], "-L", lib, f"-Wl,-rpath,{build}", f"-Wl,-rpath,{lib}"]
        env["VK_DRIVER_FILES"] = os.environ.get("VK_DRIVER_FILES", str(lib / "vk_swiftshader_icd.json"))
    flags += ["-lvulkan"]
    return flags, env


def main():
    require_posix_host("check_core.py")
    with tempfile.TemporaryDirectory(prefix="obelisk-core-check-") as temp:
        build = Path(temp).resolve()
        probe = build / "probe"
        flags, env = vulkan_probe(build)
        run(["cc", "-std=gnu11", "-Wall", "-Wextra", "-Werror", SUITE / "probe.c", "-o", probe, *flags, *DL_LIBS])
        check_layout(probe, build / "default", env)
        work = build / "fixtures"
        work.mkdir()
        prepare_media(work, build / "default")
        for mode in ("default", "fixed-clock", "diagnostic", "firmware-probe"):
            library = build_core(build / mode, mode)
            print(f"Checking {mode} core", flush=True)
            run([probe, "default" if mode == "fixed-clock" else mode, library, work], cwd=build, timeout=120, env=env)
            if mode == "default":
                # The second run appends scanout to an open list on hosts
                # that guarantee an orderly context teardown.
                run([probe, mode, library, work], cwd=build, timeout=120,
                    env={**env, "OBELISK_PROBE_CONTROLLED_DESTROY": "1",
                         "OBELISK_PROBE_REJECT_SUBMIT": "1"})


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        raise SystemExit(str(error)) from None
