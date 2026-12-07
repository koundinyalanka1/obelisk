import argparse
import hashlib
from pathlib import Path
from tempfile import TemporaryDirectory
from urllib.request import urlopen


REVISION = "baee906ef35b99283f9a1a060a2ce5ac86159b63"
SOURCE = f"https://raw.githubusercontent.com/libretro/RetroArch/{REVISION}/libretro-common/include"
HEADERS = ("libretro.h", "libretro_vulkan.h")


def verified_digest(header, data):
    digest = hashlib.sha256(data).hexdigest()
    if header.with_suffix(".h.sha256").read_text(encoding="ascii").strip() != f"{digest}  {header.name}":
        raise ValueError(f"{header.name}: checksum mismatch (sha256={digest})")
    return digest


def main():
    parser = argparse.ArgumentParser(description="Verify the pinned Libretro headers; offline by default.")
    parser.add_argument("--header", choices=HEADERS)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--check", action="store_true", help="verify local bytes")
    mode.add_argument("--refresh", action="store_true", help="download and verify the pinned revision")
    args = parser.parse_args()
    for name in (args.header,) if args.header else HEADERS:
        header = Path(__file__).resolve().with_name(name)
        if args.refresh:
            with urlopen(f"{SOURCE}/{name}", timeout=60) as response:
                data = response.read()
            verified_digest(header, data)
            with TemporaryDirectory(dir=header.parent) as temp:
                staged = Path(temp) / name
                staged.write_bytes(data)
                staged.replace(header)
        data = header.read_bytes()
        print(f"Verified {name}: {len(data)} bytes, sha256={verified_digest(header, data)}")


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError) as error:
        raise SystemExit(str(error)) from None
