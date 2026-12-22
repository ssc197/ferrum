#!/usr/bin/env python3
"""Fail when the release program grows noticeably bigger or slower.

Usage: python3 -I scripts/size-limits.py [--no-build | --bin FILE] [--report-times] [--limits FILE]

Builds ferrum as the Linux packages ship it (--no-default-features --features gpu; CARGO_TARGET_DIR is
honoured) and measures it in script mode with the CPU renderer: no window, no GPU, no network, and fresh
temporary directories for the configuration, so nothing of the user's is read. Linux only.

The baselines and margins are in scripts/size-limits.txt.

  --no-build       measure the binary already in the target directory
  --bin FILE       measure this binary
  --report-times   print the two times but do not fail on them (for machines that did not set the baselines,
                   such as CI runners; size and memory are still enforced)
  --limits FILE    another limits file
"""

import argparse
import json
import os
import re
import statistics
import subprocess
import sys
import tempfile
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
LIMITS = REPO / "scripts" / "size-limits.txt"
BUILD = ["cargo", "build", "--release", "-p", "ferrum", "--locked", "--no-default-features", "--features", "gpu"]
MEMORY_RUNS, START_RUNS, REDRAWS = 3, 7, 30
SIZE = (1280, 800)
# name -> (what it is, unit shown, unit's size in the file's unit, is a time)
METRICS = {
    "binary_bytes": ("size of the program file", "MB", 1e6, False),
    "memory_folder_kb": ("private memory, a folder open", "MB", 1024.0, False),
    "memory_file_kb": ("private memory, a 6000-line Rust file shown", "MB", 1024.0, False),
    "start_cpu_ms": ("CPU time to start, show a folder and quit", "ms", 1.0, True),
    "redraw_ms": ("full redraw of the window", "ms", 1.0, True),
}


def fail(message):
    print(f"size-limits: {message}", file=sys.stderr)
    sys.exit(2)


def read_limits(path):
    limits = {}
    for number, line in enumerate(path.read_text().splitlines(), 1):
        fields = line.split("#")[0].split()
        if not fields:
            continue
        if len(fields) != 3 or fields[0] not in METRICS or not fields[2].endswith("%"):
            fail(f"{path}:{number}: expected `name baseline margin%` with a known name")
        limits[fields[0]] = (float(fields[1]), float(fields[2][:-1]))
    missing = [name for name in METRICS if name not in limits]
    if missing:
        fail(f"{path}: no line for {', '.join(missing)}")
    return limits


def build():
    target = Path(os.environ.get("CARGO_TARGET_DIR") or REPO / "target").resolve()
    print("size-limits: " + " ".join(BUILD), flush=True)
    if subprocess.run(BUILD, cwd=REPO, env={**os.environ, "CARGO_TARGET_DIR": str(target)}).returncode:
        fail("the build failed")
    return target / "release" / "ferrum"


def fixture(root):
    """The same folder every time: 40 small files and one large Rust file."""
    folder = root / "folder"
    (folder / "src").mkdir(parents=True)
    for i in range(40):
        (folder / "src" / f"module_{i:02}.rs").write_text(f"pub fn value_{i}() -> u32 {{\n    {i}\n}}\n")
    body = "".join(
        f"/// Item {i}.\npub fn item_{i}(input: &[u8]) -> usize {{\n    let limit = {i};\n"
        f'    let name = "item {i}";\n    input.len().min(limit) + name.len()\n}}\n\n'
        for i in range(860)
    )
    (folder / "large.rs").write_text(body)
    return folder


def run(binary, script, paths):
    """One run with a fresh profile. Returns (stdout, CPU time of the process in ms, state dump)."""
    with tempfile.TemporaryDirectory(prefix="ferrum-limits-") as tmp:
        tmp = Path(tmp)
        for name in ("config", "state", "components", "home"):
            (tmp / name).mkdir()
        # The new folder asks whether it is trusted: answer no (the dialog ignores keys at first).
        steps = ["settle", "advance 1000", "key escape", "settle", *script]
        (tmp / "script.txt").write_text("".join(s.replace("DUMP", str(tmp / "dump.json")) + "\n" for s in steps))
        env = {
            "PATH": "/usr/bin:/bin",
            "HOME": str(tmp / "home"),
            "LANG": "C.UTF-8",
            "FERRUM_CONFIG_DIR": str(tmp / "config"),
            "FERRUM_STATE_DIR": str(tmp / "state"),
            "FERRUM_COMPONENTS_DIR": str(tmp / "components"),
            "FERRUM_RENDERER": "cpu",
            "FERRUM_RASTER_THREADS": "1",
            "FERRUM_LOG": "warn",
        }
        with open(tmp / "out.txt", "w+") as out, open(tmp / "err.txt", "w+") as err:
            child = subprocess.Popen(
                [str(binary), "--script", str(tmp / "script.txt"), "--size", f"{SIZE[0]}x{SIZE[1]}", *map(str, paths)],
                env=env, cwd=tmp, stdin=subprocess.DEVNULL, stdout=out, stderr=err,
            )
            # The script mode has its own cap on each step, so this wait ends.
            _, status, usage = os.wait4(child.pid, 0)
            child.returncode = os.waitstatus_to_exitcode(status)
            out.seek(0)
            err.seek(0)
            if child.returncode:
                fail(f"ferrum ended with {child.returncode}:\n{err.read()}")
            dump = json.loads((tmp / "dump.json").read_text()) if (tmp / "dump.json").exists() else None
            return out.read(), (usage.ru_utime + usage.ru_stime) * 1000.0, dump


def private_memory_kb(binary, folder, file):
    """Median private, not file-backed memory (RssAnon) after the window was drawn."""
    values = []
    for _ in range(MEMORY_RUNS):
        script = ["bench-paint 1", "settle", "wait 300"]
        if file:
            script.insert(0, "wait-for 15000 /active/loaded == true")
        _, _, dump = run(binary, [*script, "dump-state DUMP"], [folder, *([file] if file else [])])
        kb = ((dump or {}).get("process") or {}).get("rssAnonKb")
        if not kb:
            fail("the state dump holds no /process/rssAnonKb")
        if file and not str(dump["active"].get("path", "")).endswith(file.name):
            fail(f"{file.name} was not the file shown")
        values.append(kb)
    return statistics.median(values)


def start_cpu_ms(binary, folder):
    return statistics.median(run(binary, [], [folder])[1] for _ in range(START_RUNS))


def redraw_ms(binary, folder, file):
    """The fastest of REDRAWS full redraws: a load on the machine only ever adds time."""
    script = ["wait-for 15000 /active/loaded == true"]
    for i in range(REDRAWS):
        # A new window height makes the renderer repaint every pixel.
        script += [f"resize {SIZE[0]} {SIZE[1] + 1 - i % 2}", "bench-paint 1"]
    out = run(binary, script, [folder, file])[0]
    times = [float(t) for t in re.findall(r"readback median ([0-9.]+) ms", out)]
    if len(times) != REDRAWS:
        fail(f"expected {REDRAWS} redraw times, read {len(times)}")
    return min(times)


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    group = parser.add_mutually_exclusive_group()
    group.add_argument("--no-build", action="store_true")
    group.add_argument("--bin", type=Path)
    parser.add_argument("--report-times", action="store_true")
    parser.add_argument("--limits", type=Path, default=LIMITS)
    args = parser.parse_args()
    if not sys.platform.startswith("linux"):
        fail("this check runs on Linux only")
    limits = read_limits(args.limits)
    if args.bin:
        binary = args.bin.resolve()
    elif args.no_build:
        binary = Path(os.environ.get("CARGO_TARGET_DIR") or REPO / "target").resolve() / "release" / "ferrum"
    else:
        binary = build()
    if not binary.is_file():
        fail(f"no binary at {binary}")

    with tempfile.TemporaryDirectory(prefix="ferrum-limits-fixture-") as tmp:
        folder = fixture(Path(tmp).resolve())
        large = folder / "large.rs"
        values = {
            "binary_bytes": binary.stat().st_size,
            "memory_folder_kb": private_memory_kb(binary, folder, None),
            "memory_file_kb": private_memory_kb(binary, folder, large),
            "start_cpu_ms": start_cpu_ms(binary, folder),
            "redraw_ms": redraw_ms(binary, folder, large),
        }

    over = []
    print(f"{'':46}{'measured':>10}{'baseline':>10}{'limit':>10}")
    for name, value in values.items():
        what, unit, scale, is_time = METRICS[name]
        baseline, margin = limits[name]
        limit = baseline * (1 + margin / 100)
        verdict = "ok"
        if value > limit:
            if is_time and args.report_times:
                verdict = "over (not enforced)"
            else:
                verdict = "TOO BIG" if not is_time else "TOO SLOW"
                over.append((name, value, baseline, margin, limit))
        print(f"{what:46}{value / scale:8.1f} {unit}{baseline / scale:7.1f} {unit}{limit / scale:7.1f} {unit}  {verdict}")

    if not over:
        print("size-limits: all within the limits")
        return
    print(file=sys.stderr)
    for name, value, baseline, margin, limit in over:
        what, unit, scale, is_time = METRICS[name]
        print(
            f"size-limits: {what} grew to {value / scale:.1f} {unit}: {(value - baseline) / scale:.1f} {unit} "
            f"({(value / baseline - 1) * 100:.0f}%) more than the baseline {baseline / scale:.1f} {unit}, "
            f"over the limit {limit / scale:.1f} {unit} (baseline + {margin:g}%).\n"
            f"  If the growth is intended, set this line in {args.limits} and commit it with the change:\n"
            f"  {name} {value:.{1 if is_time else 0}f} {margin:g}%",
            file=sys.stderr,
        )
    sys.exit(1)


if __name__ == "__main__":
    main()
