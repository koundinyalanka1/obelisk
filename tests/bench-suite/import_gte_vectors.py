"""Reproduce the offline register vectors from JaCzekanski/ps1-tests' gte/test-all/tests.c.

This is a test-asset importer, not a build step. Inputs/expectations both come
from the pinned upstream table; it never runs the target under test.
"""

import argparse
import hashlib
from pathlib import Path
import re
import struct


SOURCE_SHA256 = "10136d1335069b8f8e4d5e3f1c1f197a7c4ec1e7606ece1aa658a8c0d1706240"
COUNT = 1150
DEST = Path(__file__).resolve().parent / "fixtures" / "gte" / "test-all.le32"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("tests_c", type=Path)
    parser.add_argument("--check", action="store_true", help="compare without rewriting")
    args = parser.parse_args()
    source = args.tests_c.read_bytes().replace(b"\r\n", b"\n")
    if hashlib.sha256(source).hexdigest() != SOURCE_SHA256:
        raise SystemExit("Unexpected upstream tests.c SHA-256; expected " + SOURCE_SHA256)
    table = source.split(b"const struct test_t tests[] = {", 1)[1].split(b"\n};", 1)[0]
    words = [int(x, 16) for x in re.findall(rb"\b0x([0-9a-fA-F]{8})\b", table)]
    if len(words) != COUNT * 129:
        raise SystemExit(f"Expected {COUNT} complete register records; got {len(words)} words")
    encoded = struct.pack(f"<{len(words)}I", *words)
    if args.check:
        if DEST.read_bytes() != encoded:
            raise SystemExit("Checked-in register corpus differs from upstream")
    else:
        DEST.write_bytes(encoded)
    print(f"{COUNT} vectors, {len(encoded)} bytes, SHA-256 {hashlib.sha256(encoded).hexdigest()}")


if __name__ == "__main__":
    main()
