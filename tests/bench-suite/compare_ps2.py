"""Compare the stderr logs of two ps2_bringup gameplay runs, in guest order."""

import argparse
import itertools
import re
from pathlib import Path


FIELD = re.compile(
    r"field=(\d+) hz=(\d+\.\d+) pixels=(\d+) video=([0-9a-f]{16}) "
    r"samples=(\d+) audio=([0-9a-f]{16})"
)


def events(path):
    previous = None
    with path.open(encoding="utf-8") as lines:
        for line in lines:
            if line.startswith("field="):
                match = FIELD.fullmatch(line.rstrip())
                if not match:
                    raise ValueError("malformed field record")
                index = int(match[1])
                if previous is not None and index != previous + 1:
                    raise ValueError(f"missing or repeated field before {index}")
                previous = index
                yield ("field", *match.groups())
            elif line.startswith("SIO2 port=") and "tx=[01, 42," in line:
                yield ("pad", line.rstrip())


def compare(reference, candidate, expected):
    fields = polls = samples = 0
    pictures = set()
    for a, b in itertools.zip_longest(events(reference), events(candidate)):
        if a != b:
            if a and b and a[0] == b[0] == "field":
                names = ("number", "rate", "pixels", "video", "samples", "audio")
                changes = [name for name, x, y in zip(names, a[1:], b[1:]) if x != y]
                raise ValueError(f"reference field {a[1]} differs in {', '.join(changes)}")
            raise ValueError(f"event sequence differs after {fields} fields and {polls} polls")
        if a[0] == "pad":
            polls += 1
        else:
            fields += 1
            samples += int(a[5])
            pictures.add((a[3], a[4]))
    if not fields or fields != expected:
        raise ValueError(f"expected {expected} fields, received {fields}")
    return fields, samples, len(pictures), polls


def compare_states(reference, candidate):
    with reference.open("rb") as left, candidate.open("rb") as right:
        offset = 0
        while True:
            a, b = left.read(65536), right.read(65536)
            if a != b:
                index = next(i for i, pair in enumerate(itertools.zip_longest(a, b))
                             if pair[0] != pair[1])
                raise ValueError(f"snapshot differs at byte offset {offset + index}")
            if not a:
                if offset == 0:
                    raise ValueError("empty snapshots")
                return
            offset += len(a)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("reference", type=Path)
    parser.add_argument("candidate", type=Path)
    parser.add_argument("--fields", type=int, required=True, help="expected number of records")
    parser.add_argument("--states", nargs=2, type=Path, metavar=("BEFORE", "AFTER"),
                        help="compare raw snapshots at the same guest boundary")
    args = parser.parse_args()
    try:
        fields, samples, pictures, polls = compare(args.reference, args.candidate, args.fields)
        if args.states:
            compare_states(*args.states)
    except (OSError, ValueError) as error:
        parser.exit(1, f"{error}\n")
    print(f"matched {fields} fields, {samples} stereo frames, {pictures} distinct pictures, "
          f"{polls} recorded pad polls" + (" and snapshots" if args.states else ""))


if __name__ == "__main__":
    main()
