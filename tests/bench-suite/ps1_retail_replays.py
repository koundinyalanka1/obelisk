"""Cold boot and verify the archived retail scenes using the C probe with observer.patch."""
import argparse
import csv
import hashlib
import io
import os
import re
import subprocess
import sys
import zipfile
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path


def sha256(path):
    digest = hashlib.sha256()
    with path.open("rb") as data:
        for chunk in iter(lambda: data.read(256 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def verify(args, disc, scene):
    directory = args.output / disc.stem
    directory.mkdir()
    start = directory / "start.state"
    options = {"SYSTEM": args.system, "SCRIPT": scene["input_timeline_hex"]}
    command = [args.probe, "operator-rom", args.core, disc]
    base_env = {key: value for key, value in os.environ.items()
                if not key.startswith("OBELISK_OPERATOR_") and key != "MATRIX_SEED"}

    def run(label, settings, seed=False):
        env = dict(base_env)
        env.update({"OBELISK_OPERATOR_" + key: str(value) for key, value in settings.items()})
        if seed:
            env["MATRIX_SEED"] = "1"
        with (directory / (label + ".log")).open("w") as log:
            result = subprocess.run(command, env=env, stdout=log, stderr=subprocess.STDOUT)
        return result.returncode, (directory / (label + ".log")).read_text(errors="replace")

    first = int(scene["first_field"])
    count = int(scene["field_count"])
    if scene["incomplete_opt_in"] == "True":
        code, log = run("strict", dict(options, FIELDS=1))
        if code == 0 or "(0 fields executed)" not in log:
            raise ValueError("expected strict refusal before execution")
        options["INCOMPLETE_DISC"] = "enabled"

    code, cold = run("boot", dict(options, FIELDS=first, END_STATE=start, MEASURE_FROM=0), seed=True)
    if code or f"Disc field {first - 1}: running" not in cold:
        raise ValueError("cold boot did not reach the checkpoint")
    if sha256(start) != scene["start_state_sha256"]:
        raise ValueError("cold-boot state differs from the archive")
    video = re.findall(r"^frames-crc 0 ([0-9a-f]{8})$", cold, re.MULTILINE)
    audio = re.findall(r"^PCM batch: .* hash ([0-9a-f]{16})$", cold, re.MULTILINE)
    if len(video) != 1 or len(audio) != 1:
        raise ValueError("missing cold-boot video or audio observer")

    end = directory / "end.state"
    pcm = directory / "audio.pcm"
    image = directory / "last.ppm"
    code, replay = run("replay", dict(options, FIELDS=first + count, MEASURE_FROM=first,
                                      START_STATE=start, END_STATE=end, PCM_FROM=first, PCM=pcm,
                                      FRAME=image))
    if code or replay.count(f"Disc field {first + count - 1}: running") != 2:
        raise ValueError("scene did not complete twice")
    crcs = re.findall(r"^frames-crc [01] ([0-9a-f]{8})$", replay, re.MULTILINE)
    if crcs != [scene["all_fields_crc32"]] * 2:
        raise ValueError("scene video differs from the archive")
    for file, key in [(end, "end_state_sha256"), (pcm, "stereo_pcm_sha256"), (image, "last_ppm_sha256")]:
        if sha256(file) != scene[key]:
            raise ValueError(key + " differs from the archive")
    return video[0], audio[0]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("probe", "core", "system", "discs", "output"):
        parser.add_argument("--" + name, required=True, type=Path)
    parser.add_argument("--jobs", type=int, default=1, help="parallel correctness runs on the host")
    args = parser.parse_args()
    if args.jobs < 1:
        parser.error("--jobs must be positive")
    for name in ("probe", "core", "system", "discs"):
        setattr(args, name, getattr(args, name).resolve(strict=True))
    args.output = args.output.resolve()
    args.output.mkdir(parents=True)
    archive = Path(__file__).resolve().parents[2] / "docs/measurements/ps1-25-game-replays.zip"
    with zipfile.ZipFile(archive) as corpus:
        scenes = list(csv.DictReader(io.StringIO(corpus.read("scenes.csv").decode())))
    discs = {}
    for file in args.discs.rglob("*"):
        if file.suffix.lower() in (".chd", ".cue", ".iso"):
            discs.setdefault(file.stem, []).append(file)

    def check(scene):
        name = scene["disc"]
        try:
            matches = discs.get(name, [])
            if len(matches) != 1:
                raise ValueError(f"found {len(matches)} matching images")
            video, audio = verify(args, matches[0], scene)
            row = (name, scene["first_field"], video, audio, "pass")
        except (ValueError, OSError) as error:
            row = (name, scene["first_field"], "", "", str(error))
        print(f"{name}: {row[-1]}", flush=True)
        return row

    with ThreadPoolExecutor(max_workers=args.jobs) as pool:
        results = list(pool.map(check, scenes))
    with (args.output / "results.csv").open("w", newline="") as out:
        writer = csv.writer(out)
        writer.writerow(("disc", "boot_fields", "boot_video_crc32", "boot_pcm_fnv64", "result"))
        writer.writerows(results)
    return int(any(row[-1] != "pass" for row in results))


if __name__ == "__main__":
    sys.exit(main())
