#!/usr/bin/env python3
"""One Dell boot: does a new window draw while every other core is busy?

usage: python3 -I scripts/wyse-starve-test.py --stick IMG --kernel IMG --cpio CPIO --out DIR [--hogs N]

N busy programs (3 by default, one for each core that runs programs) are started, then Calculator
is opened. Its orange keys must be on the screen within ten seconds, and the busy programs must
still be getting their share. Up to 0.173 the window stayed blank until a busy program ended: a
group posted its thread to a freed core again before the window apps were looked at.

Run it inside a turn: vm-turn.py --limit 900 -- python3 -I scripts/...
"""
import argparse
import os
import re
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
sys.dont_write_bytecode = True
import deskrig

ORANGE = (255, 159, 10)


def main():
    p = argparse.ArgumentParser()
    for name in ("--stick", "--kernel", "--cpio", "--out"):
        p.add_argument(name, required=True)
    p.add_argument("--hogs", type=int, default=3)
    a = p.parse_args()
    good = True

    def case(name, ok, detail):
        nonlocal good
        good &= bool(ok)
        print("starve: %-28s %s  %s" % (name, "PASS" if ok else "FAIL", detail), flush=True)

    d = deskrig.Desk(a.stick, a.kernel, a.cpio, a.out)
    try:
        d.login()
        d.ask("echo 'while true do end' > /tmp/hog.lua")
        d.ask("zsh -c 'for i in {1..%d}; do lua /tmp/hog.lua & done'" % a.hogs)
        d.pump(4)

        def used():
            rows = re.findall(r"(?m)^\s*\d+\s+(\d+):(\d+)\.(\d+)\s+\S*lua", d.ask("ps ax -o pid,time,args"))
            return [int(m) * 60 + int(s) + int(c) / 100 for m, s, c in rows]

        before = used()
        case("busy_programs_run", len(before) == a.hogs and min(before, default=0) > 0.5, "cpu seconds %s" % before)
        frm, start = len(d.text), time.monotonic()
        d.give("/Applications/calculator.app")
        m = d.window("Calculator", frm, 60)
        x, y, w, h = (int(m[i]) for i in range(2, 6))
        hits = n = 0
        while time.monotonic() - start < 60:
            hits, n, _ = d.find(d.shot(), ORANGE, (x, y, x + w, y + h))
            if hits * 20 > n:
                break
            d.pump(0.5)
        took = time.monotonic() - start
        d.shot("calculator")
        case("window_drawn_when_busy", hits * 20 > n and took < 10, "%d of %d samples orange after %.1f s" % (hits, n, took))
        after = used()
        gain = [b - a for a, b in zip(before, after)]
        case("busy_programs_go_on", len(after) == a.hogs and min(gain, default=0) > 0.2 * took, "cpu seconds gained %s" % [round(g, 1) for g in gain])
        print("starve: " + " ".join(re.findall(r"(?m)^reclaims.*|^core0_worst pass_us \d+", d.ask("cat /proc/bramble/speed"))))
    finally:
        d.stop()
    print("starve: " + ("all ok" if good else "FAILED"))
    return 0 if good else 1


if __name__ == "__main__":
    sys.exit(main())
