"""Measure the companion egui player with compositor feedback. Run from repo root."""
import argparse
import csv
import json
import os
from pathlib import Path
import re
import resource
import subprocess
import tempfile


def percentile(values, p):
    return sorted(values)[int((len(values) - 1) * p)]


def trial(fps, number, directory, seconds):
    player = Path("../wgpu-video-examples/target/release/egui-player")
    stem = directory / f"wayland-{fps}-{number}"
    # A failed run should leave previous evidence intact.
    with tempfile.TemporaryDirectory(dir=directory) as work:
        path = Path(work) / "trace.csv"
        clip = Path(f"fixtures/bench-{fps}.mkv")
        if seconds:
            short = Path(work) / "short.mkv"
            subprocess.run(["ffmpeg", "-v", "error", "-i", clip, "-t", str(seconds),
                            "-map", "0", "-c", "copy", short], check=True)
            clip = short
        before = resource.getrusage(resource.RUSAGE_CHILDREN)
        with path.open("w") as trace:
            result = subprocess.run(
                [str(player), str(clip)],
                stdout=trace, stderr=subprocess.PIPE, timeout=150, text=True,
                env=dict(os.environ, VIDEO_TRACE="1", VIDEO_EXIT="1", VIDEO_MUTE="1"),
            )
        after = resource.getrusage(resource.RUSAGE_CHILDREN)
        cpu = after.ru_utime + after.ru_stime - before.ru_utime - before.ru_stime
        line = next((s for s in result.stderr.splitlines() if s.startswith("PlaybackStats ")), "")
        counts = {k: int(v) for k, v in re.findall(r"(\w+): (\d+)", line)}
        if (result.returncode or "Some(Hardware)" not in line or "ERROR:" in result.stderr
                or counts.get("frames", 0) < ((seconds or 122) - 2) * fps
                or counts.get("audio_clock_frames", 0) < 0.95 * counts["frames"]
                or counts["upload_bytes"] or counts["download_bytes"]):
            raise RuntimeError(f"Expected a complete hardware run with audio timing\n{result.stderr}")
        with path.open() as trace:
            rows = [list(map(int, r[1:])) for r in csv.reader(trace) if r and r[0] == "present"]
        samples = [r for r in rows if r[0] > 2 * fps]
        if not samples or len(rows) != counts["feedback_count"]:
            raise RuntimeError("Missing or stale Wayland feedback")
        err = [abs(r[1]) for r in samples]
        skew = [abs(r[2]) for r in samples]
        report = dict(
            fps=fps, trial=number, **counts,
            process_cpu_ms_per_frame=cpu * 1000 / counts["frames"],
            placebo_pass_ms_per_frame=counts["gpu_pass_ns"] / 1e6 / counts["frames"],
            refresh_us=percentile([r[3] for r in samples], 0.5),
            p95_prediction_error_us=percentile(err, 0.95),
            p50_media_skew_us=percentile(skew, 0.5),
            p95_media_skew_us=percentile(skew, 0.95),
            max_media_skew_us=max(skew),
        )
        path.replace(stem.with_suffix(".csv"))
        stem.with_suffix(".json").write_text(json.dumps(report, indent=2) + "\n")
        print(report, flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("trials", type=int, nargs="?", default=3)
    parser.add_argument("--out", type=Path, default=Path("benchmarks"))
    parser.add_argument("--fps", type=int, choices=[24, 60], nargs="+", default=[24, 60])
    parser.add_argument("--seconds", type=int, help="Remux a short excerpt before measuring")
    args = parser.parse_args()
    if args.seconds is not None and not 5 <= args.seconds <= 122:
        parser.error("--seconds must be between 5 and 122")
    args.out.mkdir(parents=True, exist_ok=True)
    for fps in args.fps:
        for number in range(1, args.trials + 1):
            trial(fps, number, args.out, args.seconds)
