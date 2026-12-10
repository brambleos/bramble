#!/usr/bin/env python3
import datetime
import os
import subprocess
import sys
import zoneinfo


def main():
    tool, root = sys.argv[1], sys.argv[2]
    proc = subprocess.Popen([tool, root], stdout=subprocess.PIPE, text=True)
    zone, name = None, None
    zones = samples = edges = 0
    bad = []

    def theirs(t):
        d = datetime.datetime.fromtimestamp(t, zone)
        return int(d.utcoffset().total_seconds()), d.tzname()

    for line in proc.stdout:
        kind, rest = line[0], line[2:].rstrip("\n")
        if kind == "Z":
            name = rest
            with open(os.path.join(root, name), "rb") as f:
                zone = zoneinfo.ZoneInfo.from_file(f, key=name)
            zones += 1
            continue
        parts = rest.split(" ")
        if kind == "S":
            t, want = int(parts[0]), (int(parts[1]), parts[2])
            samples += 1
            if theirs(t) != want and len(bad) < 20:
                bad.append(f"{name} at {t}: bramble-tz {want}, zoneinfo {theirs(t)}")
        elif kind == "T":
            t = int(parts[0])
            before, after = (int(parts[1]), parts[2]), (int(parts[3]), parts[4])
            edges += 1
            if (before == after and parts[5] != "1") or theirs(t - 1) != before or theirs(t) != after:
                if len(bad) < 20:
                    bad.append(f"{name} change at {t}: bramble-tz {before} -> {after}, zoneinfo {theirs(t - 1)} -> {theirs(t)}")
    status = proc.wait()
    if status != 0:
        bad.append(f"tz-host exited with {status}")
    if zones < 300:
        bad.append(f"only {zones} zones in {root}")
    for b in bad:
        print("FAIL:", b)
    if bad:
        return 1
    print(f"tz host: {zones} zones, {samples} samples and {edges} changes from 1940 to 2045 agree with Python's zoneinfo")
    return 0


if __name__ == "__main__":
    sys.exit(main())
