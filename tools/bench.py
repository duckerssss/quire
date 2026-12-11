#!/usr/bin/env python3
"""Startup benchmark for mded.

Usage: python3 tools/bench.py [EXE] [-n RUNS] [--files FILE...]
EXE defaults to target/release/quire (relative to the project root).

Runs `EXE --bench FILE` repeatedly. mded prints to stderr:
    commit  <ms since its own t0> <CLOCK_MONOTONIC ns>
    present <ms since its own t0> <CLOCK_MONOTONIC ns>
and exits after the first frame callback. Times here are measured from just before
Popen (time.monotonic_ns uses the same CLOCK_MONOTONIC on Linux), so they include
exec, dynamic linking and everything else the user would wait for.

Gates: median commit time < 20 ms for sample.md, < 40 ms for bible.md. Exit 1 on failure.
"""
import argparse
import os
import statistics
import subprocess
import sys
import time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
GATES = {"sample.md": 20.0, "bible.md": 40.0}


def run_once(exe, path, timeout):
    t_start = time.monotonic_ns()
    p = subprocess.Popen([exe, "--bench", path], stdout=subprocess.DEVNULL,
                         stderr=subprocess.PIPE, text=True)
    try:
        _, err = p.communicate(timeout=timeout)
    except subprocess.TimeoutExpired:
        p.kill()
        p.communicate()
        return None, None, "timeout"
    commit = present = None
    for line in err.splitlines():
        parts = line.split()
        if len(parts) == 3 and parts[0] in ("commit", "present"):
            try:
                ms = (int(parts[2]) - t_start) / 1e6
            except ValueError:
                continue
            if parts[0] == "commit":
                commit = ms
            else:
                present = ms
    if commit is None:
        return None, None, "rc=%d: %s" % (p.returncode, err.strip()[-300:])
    return commit, present, None


def pct(xs, q):
    xs = sorted(xs)
    if not xs:
        return float("nan")
    k = (len(xs) - 1) * q
    lo, hi = int(k), min(int(k) + 1, len(xs) - 1)
    return xs[lo] + (xs[hi] - xs[lo]) * (k - lo)


def fmt(xs):
    if not xs:
        return "no data"
    return "median %6.2f  p90 %6.2f  min %6.2f" % (statistics.median(xs), pct(xs, 0.9), min(xs))


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("-n", type=int, default=20, help="runs per file (default 20)")
    ap.add_argument("--timeout", type=float, default=5.0)
    ap.add_argument("--files", nargs="+", default=["sample.md", "bible.md"],
                    help="markdown files (default: sample.md bible.md)")
    ap.add_argument("exe", nargs="?", default=os.path.join(ROOT, "target", "release", "mded"),
                    help="mded binary (default: target/release/quire)")
    a = ap.parse_args()
    a.exe = os.path.abspath(a.exe)
    if not os.access(a.exe, os.X_OK):
        print("bench: %s is not an executable; run cargo build --release" % a.exe, file=sys.stderr)
        return 2

    if not os.environ.get("WAYLAND_DISPLAY"):
        print("bench: WAYLAND_DISPLAY not set; needs a running compositor", file=sys.stderr)
        return 2

    ok = True
    for name in a.files:
        path = name if os.path.isabs(name) else os.path.join(ROOT, name)
        run_once(a.exe, path, a.timeout)  # warmup: page cache, font cache
        commits, presents, errors = [], [], []
        for _ in range(a.n):
            c, p, e = run_once(a.exe, path, a.timeout)
            if e:
                errors.append(e)
                continue
            commits.append(c)
            if p is not None:
                presents.append(p)
        base = os.path.basename(path)
        gate = GATES.get(base)
        med = statistics.median(commits) if commits else float("inf")
        passed = gate is None or (med < gate and not errors)
        ok &= passed
        verdict = "" if gate is None else ("PASS" if passed else "FAIL") + " (gate %.0f ms)" % gate
        print("%-10s commit  %s  %s" % (base, fmt(commits), verdict))
        print("%-10s present %s" % ("", fmt(presents)))
        if errors:
            print("%-10s %d/%d runs failed, first: %s" % ("", len(errors), a.n, errors[0]))
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
