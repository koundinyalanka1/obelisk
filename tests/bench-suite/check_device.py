"""Run the Rust workspace tests and the C release probes on a mobile target.

The core, test executables and C frontend are cross-compiled for the device and
executed there: in an iOS Simulator (macOS with Xcode) or on an Android device
or emulator over adb. This checks that the same library loads and behaves
identically on the device's OS, libc and ABI. It does not measure performance,
presentation or memory, and does not replace the physical-device gate (0D).
"""

import argparse
import json
import os
from pathlib import Path
import re
import shlex
import shutil
import subprocess
import sys
import tempfile

from inputs import prepare_headers

sys.dont_write_bytecode = True
from check_core import ROOT, SUITE, build_core, prepare_media, run  # noqa: E402

CORE = "libobelisk_psx_libretro"
ANDROID_ABIS = {
    # abi: (Rust triple, NDK clang prefix)
    "arm64-v8a": ("aarch64-linux-android", "aarch64-linux-android"),
    "armeabi-v7a": ("armv7-linux-androideabi", "armv7a-linux-androideabi"),
    "x86_64": ("x86_64-linux-android", "x86_64-linux-android"),
    "x86": ("i686-linux-android", "i686-linux-android"),
}
CHUNK = 1 << 20


def env_key(triple):
    return triple.upper().replace("-", "_").replace(".", "_")


def find_ndk():
    for name in ("ANDROID_NDK_HOME", "ANDROID_NDK_ROOT", "ANDROID_NDK"):
        path = os.environ.get(name)
        if path and Path(path, "toolchains/llvm/prebuilt").is_dir():
            return Path(path)
    for name in ("ANDROID_HOME", "ANDROID_SDK_ROOT"):
        sdk = os.environ.get(name)
        ndks = sorted(Path(sdk, "ndk").glob("*/toolchains/llvm/prebuilt"),
                      key=lambda p: [int(x) for x in re.findall(r"\d+", p.parent.parent.parent.name)]) if sdk else []
        if ndks:
            return ndks[-1].parent.parent.parent
    raise SystemExit("Android NDK not found: set ANDROID_NDK_HOME (see docs/building.md#platform-packages)")


class IosSimulator:
    triple = "aarch64-apple-ios-sim"
    library = f"{CORE}.dylib"

    def __init__(self, device):
        if sys.platform != "darwin" or not shutil.which("xcrun"):
            raise SystemExit("The iOS Simulator needs macOS with Xcode.")
        listing = json.loads(run(["xcrun", "simctl", "list", "devices", "available", "--json"], capture=True))
        devices = [d for runtime, ds in listing["devices"].items() if "iOS" in runtime for d in ds]
        if device:
            devices = [d for d in devices if device in (d["udid"], d["name"])]
        else:
            devices.sort(key=lambda d: (d["state"] != "Booted", "iPhone" not in d["name"]))
        if not devices:
            raise SystemExit(f"No available iOS Simulator device{' named ' + device if device else ''}.")
        self.udid, self.name = devices[0]["udid"], devices[0]["name"]
        self.booted_here = devices[0]["state"] != "Booted"
        if self.booted_here:
            run(["xcrun", "simctl", "boot", self.udid])
            run(["xcrun", "simctl", "bootstatus", self.udid, "-b"])
        self.description = f"iOS Simulator {self.name} ({self.udid})"
        self.env = {"SDKROOT": run(["xcrun", "--sdk", "iphonesimulator", "--show-sdk-path"], capture=True).strip(),
                    "IPHONEOS_DEPLOYMENT_TARGET": "14.0"}
        self.cc = ["xcrun", "--sdk", "iphonesimulator", "clang", "-arch", "arm64",
                   "-mios-simulator-version-min=14.0"]

    def stage(self, path):
        return str(path)  # Simulator processes read the host file system directly.

    def run(self, args, *, capture=False, timeout=None, env=None):
        return run(["xcrun", "simctl", "spawn", self.udid, *map(str, args)], capture=capture, timeout=timeout, env=env)

    def close(self):
        if self.booted_here:
            run(["xcrun", "simctl", "shutdown", self.udid])


class Android:
    def __init__(self, serial, abi, api):
        adb = shutil.which("adb") or next(
            (str(p) for v in ("ANDROID_HOME", "ANDROID_SDK_ROOT") if os.environ.get(v)
             for p in [Path(os.environ[v], "platform-tools", "adb")] if p.is_file()), None)
        if not adb:
            raise SystemExit("adb not found (Android SDK platform-tools)")
        serial = serial or os.environ.get("ANDROID_SERIAL")
        if not serial:
            attached = [line.split()[0] for line in run([adb, "devices"], capture=True).splitlines()[1:]
                        if line.strip().endswith("device")]
            if len(attached) != 1:
                raise SystemExit(f"Name one Android device with --serial or ANDROID_SERIAL (attached: {attached})")
            serial = attached[0]
        self.adb = [adb, "-s", serial]
        props = run([*self.adb, "shell", "getprop ro.product.cpu.abilist; getprop ro.build.version.release; "
                     "getprop ro.build.version.sdk; getprop ro.product.model; getconf PAGESIZE"], capture=True)
        abilist, release, sdk, model, page = (props.strip().splitlines() + [""] * 5)[:5]
        abi = abi or abilist.split(",")[0]
        if abi not in ANDROID_ABIS or abi not in abilist.split(","):
            raise SystemExit(f"Device ABIs are {abilist!r}; cannot run {abi!r}")
        self.triple, prefix = ANDROID_ABIS[abi]
        self.library = f"{CORE}.so"
        ndk = find_ndk()
        clang = next(ndk.glob(f"toolchains/llvm/prebuilt/*/bin/{prefix}{api}-clang"), None)
        if clang is None:
            raise SystemExit(f"NDK {ndk} has no {prefix}{api}-clang")
        self.cc = [str(clang.with_name(f"{prefix}{max(24, api)}-clang"))]
        self.env = {
            f"CARGO_TARGET_{env_key(self.triple)}_LINKER": str(clang),
            f"CARGO_TARGET_{env_key(self.triple)}_RUSTFLAGS": "-C link-arg=-Wl,-z,max-page-size=16384",
        }
        self.remote = f"/data/local/tmp/obelisk-check-{os.getpid()}"
        run([*self.adb, "shell", f"rm -rf {self.remote} && mkdir -p {self.remote}"])
        self.description = (f"Android {release} (API {sdk}) {model} [{serial}], {abi}, "
                            f"{page}-byte pages, NDK {ndk.name} API {api}")

    def stage(self, path):
        path = Path(path)
        remote = f"{self.remote}/{path.name}"
        if path.is_dir():
            run([*self.adb, "shell", f"mkdir -p {remote}"])
            for child in sorted(path.iterdir()):
                self._push_file(child, f"{remote}/{child.name}")
        else:
            self._push_file(path, remote)
        return remote

    def _push_file(self, path, remote):
        size = path.stat().st_size
        if size <= 64 * CHUNK:
            run([*self.adb, "push", "-q", path, remote])
            return
        # Recreate a large sparse fixture on the device from its non-zero chunks.
        run([*self.adb, "shell", f"rm -f {remote} && truncate -s {size} {remote}"])
        with path.open("rb") as source, tempfile.TemporaryDirectory(prefix="obelisk-chunk-") as temp:
            index = 0
            while chunk := source.read(CHUNK):
                if chunk != bytes(len(chunk)):
                    piece = Path(temp, "chunk")
                    piece.write_bytes(chunk)
                    run([*self.adb, "push", "-q", piece, f"{self.remote}/.chunk"])
                    run([*self.adb, "shell", f"dd if={self.remote}/.chunk of={remote} bs={CHUNK} seek={index} "
                         f"conv=notrunc 2>/dev/null && rm {self.remote}/.chunk"])
                index += 1

    def run(self, args, *, capture=False, timeout=None):
        command = " ".join(shlex.quote(str(a)) for a in args)
        return run([*self.adb, "shell", f"cd {self.remote} && {command}"], capture=capture, timeout=timeout)

    def close(self):
        run([*self.adb, "shell", f"rm -rf {self.remote}"])


def probe_flags(device):
    if isinstance(device, IosSimulator):
        return ["-I", prepare_headers(), "-DOBELISK_METAL_PROBE", "-fobjc-arc", SUITE / "metal_probe.m",
                "-framework", "Foundation", "-framework", "Metal", "-framework", "CoreVideo"]
    return ["-DOBELISK_VULKAN_PROBE", "-I", prepare_headers(), SUITE / "ps1_vulkan_probe.c", "-lvulkan", "-ldl"]


def test_executables(device, target, features):
    output = run(["cargo", "test", "--workspace", "--locked", "--offline", "--no-run", "--target", device.triple,
                  "--target-dir", target, "--message-format=json-render-diagnostics", *features],
                 capture=True, env=device.env)
    for line in output.splitlines():
        message = json.loads(line)
        if message["reason"] == "compiler-artifact" and message["profile"]["test"] and message["executable"]:
            yield Path(message["executable"])


def run_rust_tests(device, target, features, label):
    passed = ignored = 0
    for executable in test_executables(device, target, features):
        output = device.run([device.stage(executable)], capture=True, timeout=600)
        results = re.findall(r"test result: ok\. (\d+) passed; 0 failed; (\d+) ignored", output)
        if len(results) != 1:
            raise SystemExit(f"{executable.name}: no passing test summary\n{output}")
        passed += int(results[0][0])
        ignored += int(results[0][1])
    print(f"Rust tests ({label}) on device: {passed} passed, {ignored} ignored", flush=True)


def check_layout(device, probe, target):
    c = device.run([probe, "--layout"], capture=True)
    output = run(["cargo", "build", "--locked", "--offline", "-p", "obelisk-abi", "--example", "abi_layout",
                  "--target", device.triple, "--target-dir", target, "--message-format=json-render-diagnostics"],
                 capture=True, env=device.env)
    example = next(Path(m["executable"]) for m in map(json.loads, output.splitlines())
                   if m["reason"] == "compiler-artifact" and m.get("executable"))
    rust = device.run([device.stage(example)], capture=True)
    if len(c.splitlines()) != 19 or c != rust:
        raise SystemExit(f"C and Rust layouts differ on device:\nC:\n{c}\nRust:\n{rust}")
    print("C and Rust layouts match on device:\n" + c, end="", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("platform", choices=("ios-simulator", "android"))
    parser.add_argument("--device", help="iOS Simulator name or UDID (default: a booted or available iPhone)")
    parser.add_argument("--serial", help="adb serial (default: ANDROID_SERIAL, or the only attached device)")
    parser.add_argument("--abi", choices=sorted(ANDROID_ABIS), help="Android ABI (default: the device's primary ABI)")
    parser.add_argument("--api", type=int, default=int(os.environ.get("OBELISK_ANDROID_API", 21)),
                        help="minimum Android API level to build for (default: 21)")
    args = parser.parse_args()

    device = IosSimulator(args.device) if args.platform == "ios-simulator" else Android(args.serial, args.abi, args.api)
    try:
        print(f"Target: {device.description}; {device.triple}", flush=True)
        with tempfile.TemporaryDirectory(prefix="obelisk-device-check-") as temp:
            build = Path(temp).resolve()
            run_rust_tests(device, build / "tests", [], "default features")
            run_rust_tests(device, build / "tests", ["--all-features"], "all features")
            probe = build / "probe"
            run([*device.cc, "-std=gnu11", "-Wall", "-Wextra", "-Werror", SUITE / "probe.c", "-o", probe,
                 *probe_flags(device)])
            probe = device.stage(probe)
            check_layout(device, probe, build / "layout")
            work = build / "fixtures"
            work.mkdir()
            prepare_media(work, build / "host")
            fixtures = device.stage(work)
            for mode in ("default", "diagnostic"):
                library = build_core(build / mode, mode, triple=device.triple, library=device.library, env=device.env)
                staged = device.stage(library)
                device.run([probe, mode, staged, fixtures], timeout=120)
                if isinstance(device, IosSimulator) and mode == "default":
                    device.run([probe, mode, staged, fixtures], timeout=120,
                               env={"SIMCTL_CHILD_OBELISK_PROBE_METAL_V2": "1"})
        print(f"Device checks passed on {device.description}. Not a performance, presentation or 0D result.")
    finally:
        device.close()


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        raise SystemExit(str(error)) from None
