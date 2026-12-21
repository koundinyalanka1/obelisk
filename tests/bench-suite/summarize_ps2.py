"""Summarize headless ps2_bringup --features ps2-metrics runs with GPU_CASE and BENCH."""

import argparse
import csv
import re
import sys
from collections import Counter
from pathlib import Path


COUNTERS = ("wait_ticks", "wait_vu_cycles", "concurrent_unpack", "draws", "queued",
            "replayed", "scanout_replay", "covered", "submitted_samples")


def summarize(path, expected):
    total = Counter()
    previous = None
    with path.open(encoding="utf-8") as log:
        for line in log:
            if not line.startswith("metrics field="):
                continue
            header = re.match(r"metrics field=(\d+) .*?grants: \[([\d, ]+)\]", line)
            if not header:
                raise ValueError(f"{path.name} has a malformed metrics line")
            index = int(header[1])
            if previous is not None and index != previous + 1:
                raise ValueError(f"{path.name} has a field gap or repeat at {index}")
            previous = index
            grants = [int(v) for v in header[2].split(",")]
            values = dict(re.findall(r"\b(\w+): (\d+)", line))
            if len(grants) != 4 or not all(key in values for key in COUNTERS):
                raise ValueError(f"{path.name} lacks required counters at field {index}")
            row = {key: int(values[key]) for key in COUNTERS}
            if (row["queued"] != row["replayed"] or row["scanout_replay"] > row["queued"]
                    or row["submitted_samples"] > row["covered"]):
                raise ValueError(f"{path.name} has inconsistent headless counts at field {index}")
            total.update(row)
            total.update(fields=1, grants=sum(grants), pending_fields=int(row["scanout_replay"] > 0))
    if total["fields"] != expected:
        raise ValueError(f"{path.name} has {total['fields']} fields, expected {expected}")
    return total


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("logs", nargs="+", type=Path)
    parser.add_argument("--fields", required=True, type=int, help="expected fields per log")
    args = parser.parse_args()
    if args.fields <= 0:
        parser.error("--fields must be positive")
    try:
        runs = [(p.name, summarize(p, args.fields)) for p in args.logs]
    except (OSError, ValueError) as exc:
        parser.error(str(exc))
    total = sum((row for _, row in runs), Counter())
    if total["draws"] and not total["covered"] and not total["queued"]:
        parser.error("no measured coverage or queued draws, check OBELISK_PS2_GPU_CASE=1")
    writer = csv.writer(sys.stdout, lineterminator="\n")
    columns = ("fields", "grants", *COUNTERS, "pending_fields")
    writer.writerow(("log", *columns, "replayed_before_scanout", "pending_sample_percent"))
    for name, row in [*runs, ("total", total)]:
        fraction = 100 * row["submitted_samples"] / row["covered"] if row["covered"] else None
        writer.writerow((name, *(row[key] for key in columns), row["replayed"] - row["scanout_replay"],
                         f"{fraction:.3f}" if fraction is not None else ""))


if __name__ == "__main__":
    main()
