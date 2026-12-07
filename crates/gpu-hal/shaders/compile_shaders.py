import argparse
import shutil
import subprocess
import tempfile
from pathlib import Path


ROOT = Path(__file__).resolve().parent
TARGET = "vulkan1.1"
SHADERS = (
    ("generate.comp", "generate.comp.spv", ()),
    ("fullscreen.vert", "fullscreen.vert.spv", ()),
    ("swap.frag", "swap.frag.spv", ()),
    ("feedback.frag", "feedback_input.frag.spv", ()),
    ("feedback.frag", "feedback_copy.frag.spv", ("-DFROM_COPY=1",)),
)


def executable(name):
    path = shutil.which(name)
    if path is None:
        raise argparse.ArgumentTypeError(f"executable not found: {name}")
    return str(Path(path).resolve())


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--compiler", type=executable, default="glslangValidator")
    parser.add_argument("--validator", type=executable, default="spirv-val")
    parser.add_argument("--check", action="store_true", help="verify checked-in bytes without replacing them")
    args = parser.parse_args()
    # Scratch output stays outside the workspace so an interrupted run never
    # leaves partial modules in the source tree.
    with tempfile.TemporaryDirectory(prefix="obelisk-spirv-") as temp:
        for source, binary, defines in SHADERS:
            destination = Path(temp, binary)
            subprocess.run(
                [args.compiler, "-V", "--target-env", TARGET, "-g0", *defines, "-o", destination, source],
                cwd=ROOT,
                check=True,
            )
            subprocess.run([args.validator, "--target-env", TARGET, destination], check=True)
        stale = []
        for _, binary, _ in SHADERS:
            generated = Path(temp, binary)
            checked_in = ROOT / binary
            if checked_in.is_file() and generated.read_bytes() == checked_in.read_bytes():
                continue
            if args.check:
                stale.append(binary)
            else:
                shutil.copyfile(generated, checked_in)
        if stale:
            parser.exit(1, "missing or stale: " + ", ".join(stale) + "\n")


if __name__ == "__main__":
    main()
