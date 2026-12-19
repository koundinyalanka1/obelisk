"""Prepare checksum-pinned inputs for the hardware and C interface tests."""
import argparse
import hashlib
from pathlib import Path
import re
import struct
from tempfile import TemporaryDirectory
from urllib.request import urlopen

OUTPUT = Path(__file__).resolve().parents[2] / "target" / "test-inputs"
LIBRETRO = "https://raw.githubusercontent.com/libretro/RetroArch/baee906ef35b99283f9a1a060a2ce5ac86159b63/libretro-common/include"
HEADERS = {
    "libretro.h": "194b45d8d4d20b5e4ea478e6d731d09326c1d299df8d83e1df3a721b3ae6ab32",
    "libretro_vulkan.h": "c6c11e4c4e792c0466e494bcfc8c10fa3d83f9b1d70e0fbf6307720d9f79823e",
}
GTE = "https://raw.githubusercontent.com/JaCzekanski/ps1-tests/f727802fead11f1daa7549285548392ef87749cb/gte/test-all/tests.c"
SOURCE_SHA256 = "10136d1335069b8f8e4d5e3f1c1f197a7c4ec1e7606ece1aa658a8c0d1706240"
VECTORS_SHA256 = "3e16d6c567c756a9a22c07f6cfb4c722dc649a950c502eef75cb3369b9182073"


def verified(path, expected):
    return path.is_file() and hashlib.sha256(path.read_bytes()).hexdigest() == expected


def fetch(name, url, expected):
    path = OUTPUT / name
    if not verified(path, expected):
        print(f"Fetching {name}", flush=True)
        with urlopen(url, timeout=60) as response:
            data = response.read().replace(b"\r\n", b"\n")
        if hashlib.sha256(data).hexdigest() != expected:
            raise ValueError(f"Unexpected SHA-256 for {name}")
        OUTPUT.mkdir(parents=True, exist_ok=True)
        with TemporaryDirectory(dir=OUTPUT) as temp:
            staged = Path(temp) / name
            staged.write_bytes(data)
            staged.replace(path)
    return path


def prepare_headers():
    for name, expected in HEADERS.items():
        fetch(name, f"{LIBRETRO}/{name}", expected)
    return OUTPUT


def prepare_vectors():
    # MIT-licensed register cases by Jakub Czekański. See fixtures/gte/LICENSE.
    dest = OUTPUT / "test-all.le32"
    if verified(dest, VECTORS_SHA256):
        return
    source = fetch("tests.c", GTE, SOURCE_SHA256).read_bytes()
    table = source.split(b"const struct test_t tests[] = {", 1)[1].split(b"\n};", 1)[0]
    words = [int(x, 16) for x in re.findall(rb"\b0x([0-9a-fA-F]{8})\b", table)]
    data = struct.pack(f"<{len(words)}I", *words)
    if len(words) != 1150 * 129 or hashlib.sha256(data).hexdigest() != VECTORS_SHA256:
        raise ValueError("GTE register table does not match the expected 1150 cases")
    dest.write_bytes(data)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("inputs", choices=("headers", "vectors", "all"))
    args = parser.parse_args()
    if args.inputs in ("headers", "all"):
        prepare_headers()
    if args.inputs in ("vectors", "all"):
        prepare_vectors()
