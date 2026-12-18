#!/usr/bin/env python3
"""The power button with the desktop up: it must ask, not switch off at once.

Usage: python3 -I scripts/wyse-power-desktop-test.py STICK.img [--limit SECONDS] [--work DIR]

Starts STICK.img in QEMU the way the installer test does (q35, UEFI, the stick on
xHCI with a USB keyboard and mouse, snapshot on), logs in as root on the console,
hands the screen to the desktop and logs in there. Then it presses the machine's
own power button through QEMU's monitor, which raises the SCI as a real button does.

PASS needs, in order:
  - the desktop says it took the power key and is asking (not the console's
    "input: power key; shutting down");
  - eight seconds later the machine is still on and has printed no S5 line;
  - the question is answered with Return, and the machine then prints its S5 line
    and QEMU ends by itself.

On the real Wyse the console used to take the key first and switch off without
asking, even with the desktop holding the keyboard and mouse.
"""

import argparse
import importlib.util
import pathlib
import shutil
import sys
import tempfile
import time

HERE = pathlib.Path(__file__).resolve().parent
_spec = importlib.util.spec_from_file_location("wyiat", HERE / "wyse-installer-app-test.py")
M = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(M)

ASKING = "desktop: power key; asking to shut down"
CONSOLE_TOOK = "input: power key; shutting down"
S5 = "power: S5, sleep types"


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("stick")
    ap.add_argument("--limit", type=float, default=600.0)
    ap.add_argument("--work")
    a = ap.parse_args()
    work = a.work or tempfile.mkdtemp(prefix="wyse-power-desk-")
    g = M.boot(work, "power", a, limit=a.limit)
    ok = False
    try:
        inst = M.Installer(g, "power")
        inst.login()
        g.wait("ready in", "the desktop to finish coming up", 90, whole=True)
        g.pump(3.0)
        g.now()
        g.monitor("system_powerdown", 1.0)
        said = g.any_of([ASKING, CONSOLE_TOOK, S5], "something to take the power key", 30)
        M.check(said == ASKING, f"the desktop takes the button and asks first (got: {said})")
        g.pump(8.0)
        M.check(g.proc.poll() is None and S5 not in g.all(), "the machine stays on while the question is up")
        g.shot("power-question", "the shut-down question")
        g.key("ret", 1.0)
        end = time.time() + 90
        while time.time() < end and g.proc.poll() is None:
            g.pump(1.0)
        M.check(S5 in g.all(), "after Return the kernel goes to S5")
        M.check(g.proc.poll() is not None, "and the machine switches off by itself")
        ok = True
    except SystemExit as e:
        if e.code not in (None, 0, 1):
            print(e.code)
    finally:
        for line in g.all().splitlines():
            if line.startswith(("power:", "input: power", "desktop: power")):
                print(f"serial| {line.strip()[:120]}")
        g.close()
        if not a.work:
            shutil.rmtree(work, ignore_errors=True)
    print("PASS" if ok else "FAIL")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
