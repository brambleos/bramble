#!/usr/bin/env python3
"""How long `python3 -c pass` takes on this machine, as the interpreter grows.

Run inside Bramble: it re-launches the interpreter N times and prints the spread, so a
change to the standard library can be compared against the same command. `pass` is the
smallest program that still costs a start-up. The first run is kept in the numbers: a
cold start is what a user of `python3 -c` sees.
"""
import argparse
import statistics
import subprocess
import sys
import time


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("-n", type=int, default=10, help="runs to time")
    ap.add_argument("--cmd", default=None, help="program instead of `pass`")
    a = ap.parse_args()
    argv = [sys.executable] + (["-c", a.cmd] if a.cmd else ["-c", "pass"])
    times = []
    for _ in range(a.n):
        t0 = time.monotonic()
        subprocess.run(argv, check=True)
        times.append((time.monotonic() - t0) * 1000.0)
    print(
        f"startup runs={len(times)} first={times[0]:.1f}ms "
        f"min={min(times):.1f}ms med={statistics.median(times):.1f}ms "
        f"max={max(times):.1f}ms mean={statistics.fmean(times):.1f}ms"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
