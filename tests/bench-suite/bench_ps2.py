"""Time two ps2_bringup binaries from one snapshot, alternating run order."""

import argparse
import csv
import os
import subprocess
import sys
from pathlib import Path


def run(probe, args, metal, queued):
    # Inherited trace, dump, save or input switches would invalidate the pair.
    env = {k: v for k, v in os.environ.items() if not k.startswith("OBELISK_PS2_")}
    env["OBELISK_PS2_BENCH"] = "1"
    if metal:
        env["OBELISK_PS2_METAL"] = "1"
        if queued:
            env["OBELISK_PS2_QUEUED"] = "1"
    env["OBELISK_PS2_LOAD"] = f"{args.start}:{args.state}"
    for key in ("sticks", "pad2", "sticks2"):
        value = getattr(args, key)
        if value is not None:
            env[f"OBELISK_PS2_{key.upper()}"] = value
    result = subprocess.run(
        [probe.resolve(), args.bios, args.disc, str(args.start + args.fields), "-", args.buttons],
        env=env, stdout=subprocess.PIPE, text=True, check=True,
    )
    rows = result.stdout.splitlines()
    stats = [row.split()[1:] for row in rows if row.startswith("bench ")]
    scanout = [row for row in rows if row.startswith("scanout ")]
    if len(stats) != 1 or len(scanout) != 1:
        raise ValueError("expected one benchmark and scanout report, build with --features reference")
    values = dict(item.split("=", 1) for item in stats[0])
    if int(values["fields"]) != args.fields or int(values["audio_frames"]) <= 0:
        raise ValueError("unexpected field count or missing PCM")
    if args.require_sound and int(values["nonzero"]) == 0:
        raise ValueError("all audio samples were silent")
    signature = (scanout[0], *(values[k] for k in ("video", "audio", "audio_frames", "nonzero", "peak")))
    return values, signature


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for key in ("baseline", "candidate", "bios", "disc", "state"):
        parser.add_argument(key, type=Path)
    parser.add_argument("--start", type=int, required=True, help="field number of the snapshot")
    parser.add_argument("--fields", type=int, default=40)
    parser.add_argument("--pairs", type=int, default=2)
    parser.add_argument("--buttons", default="0:0", help="absolute FIELD:MASK events")
    parser.add_argument("--sticks", help="absolute FIELD:RXRYLXLY events")
    parser.add_argument("--pad2")
    parser.add_argument("--sticks2")
    parser.add_argument("--require-sound", action="store_true")
    gpu = parser.add_mutually_exclusive_group()
    gpu.add_argument("--metal", action="store_true",
                     help="run both builds with headless Metal GS compute")
    gpu.add_argument("--candidate-metal", action="store_true",
                     help="run only the candidate with Metal, the baseline with software GS")
    parser.add_argument("--queued", choices=("both", "candidate"),
                        help="keep up to two Metal pictures in flight, as a frontend does")
    args = parser.parse_args()
    if min(args.fields, args.pairs) < 1 or args.start < 0:
        parser.error("start must be nonnegative and fields and pairs must be positive")
    if args.queued and not (args.metal or args.candidate_metal):
        parser.error("--queued needs --metal or --candidate-metal")
    columns = ("fields", "fields/s", "speed", "p50_ms", "p95_ms", "late", "audio_frames", "nonzero", "peak")
    results = []
    expected = None
    order = ["baseline", "candidate"]
    for pair in range(1, args.pairs + 1):
        for name in order:
            try:
                metal = args.metal or (args.candidate_metal and name == "candidate")
                queued = args.queued == "both" or (args.queued == "candidate" and name == "candidate")
                values, signature = run(getattr(args, name), args, metal, queued)
                if expected is not None and expected != signature:
                    raise ValueError("scanout or audio mismatch, compare field logs before timing")
                expected = signature
                results.append([pair, name, *(values[c] for c in columns)])
            except (KeyError, OSError, ValueError, subprocess.CalledProcessError) as error:
                parser.exit(1, f"{name} pair {pair} failed, {error}\n")
        order.reverse()
    writer = csv.writer(sys.stdout, lineterminator="\n")
    writer.writerow(["pair", "build", *columns])
    writer.writerows(results)


if __name__ == "__main__":
    main()
