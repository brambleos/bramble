#!/usr/bin/env python3
import importlib.util
import os
import re
import shutil
import subprocess
import sys
import time
from xml.sax.saxutils import escape

here = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("apps_test", os.path.join(here, "apps-test.py"))
at = importlib.util.module_from_spec(spec)
spec.loader.exec_module(at)

SERVER = "/System/Library/CoreServices/windowserver.app"
PROBE = "/System/Library/CoreServices/wsprobe.app"
CALLS = 11


def fail(why):
    print(f"\nFAIL: {why}")
    raise SystemExit(1)


def value(v):
    if isinstance(v, bool):
        return "<true/>" if v else "<false/>"
    if isinstance(v, str):
        return f"<string>{escape(v)}</string>"
    if isinstance(v, list):
        return "<array>" + "".join(value(x) for x in v) + "</array>"
    return "<dict>" + "".join(f"<key>{k}</key>{value(x)}" for k, x in v.items()) + "</dict>"


def plist(label, keys):
    body = value({"Label": label, **keys})
    return f'<?xml version="1.0" encoding="UTF-8"?>\n<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">\n<plist version="1.0">\n{body}\n</plist>\n'


def pack(tool, elf, out, name, permissions):
    args = [tool, elf, out, "--name", name, "--version", "1.0", "--launchpad", "no"]
    if permissions:
        args += ["--permissions", permissions]
    subprocess.run(args, check=True, stdout=subprocess.DEVNULL)


def make_initrd(tool, elf, system_dir, daemons_dir, stage):
    shutil.rmtree(stage, ignore_errors=True)
    system, sysapps, daemons = (os.path.join(stage, d) for d in ("system", "sysapps", "daemons"))
    for d in (system, sysapps, daemons):
        os.makedirs(d)
    for name in os.listdir(system_dir):
        shutil.copy(os.path.join(system_dir, name), system)
    for name in os.listdir(daemons_dir):
        if name != "com.bramble.windowserver.plist":
            shutil.copy(os.path.join(daemons_dir, name), daemons)
    pack(tool, elf, os.path.join(system, "windowserver.app"), "windowserver", "home")
    pack(tool, elf, os.path.join(system, "wsprobe.app"), "wsprobe", "home,shell")
    pack(tool, elf, os.path.join(sysapps, "wsapp.app"), "wsapp", "window")
    with open(os.path.join(daemons, "com.bramble.wstest.plist"), "w") as f:
        f.write(plist("com.bramble.wstest", dict(ProgramArguments=[SERVER], RunAtLoad=True)))
    with open(os.path.join(daemons, "com.bramble.wsprobe.plist"), "w") as f:
        f.write(plist("com.bramble.wsprobe", dict(ProgramArguments=[PROBE, "probe"], RunAtLoad=True, StandardOutPath="/var/log/wsprobe.log")))
    cpio = stage + ".cpio"
    subprocess.run([sys.executable, "-I", os.path.join(here, "mkcpio.py"), cpio, f"system={system}", f"sysapps={sysapps}", f"daemons={daemons}"], check=True)


def main():
    tool, elf, system_dir, daemons_dir, stage, qemu = sys.argv[1], sys.argv[2], sys.argv[3], sys.argv[4], sys.argv[5], sys.argv[6:]
    if not os.path.isfile(os.path.join(system_dir, "launchd.app")):
        fail(f"launchd.app is missing from {system_dir}; run make launchd")
    make_initrd(tool, elf, system_dir, daemons_dir, stage)
    g = at.Guest(qemu)
    results = []
    try:
        if not g.wait(rb"wstest: (all checks passed|some checks failed)", 120, 0):
            fail("the test window server never finished; last output:\n" + g.out[-3000:].decode(errors="replace"))
        out = g.out.decode(errors="replace")
        for line in re.findall(r"wstest: [^\r\n]*", out):
            print("  " + line)
        bad = re.findall(r"wstest: FAILED: [^\r\n]*", out)
        if bad:
            fail("the window server checks failed: " + "; ".join(bad))
        served = re.findall(r"windowserver: process (\d+) is serving windows", out)
        if len(served) != 1:
            fail(f"expected exactly one process serving windows, saw {served}")
        results.append("launchd started the window server, which got the screen calls")
        results.append("password check: wrong password refused, retry waits, the right one logs in, no hashes leave the kernel")
        results.append("relay: an app's two windows, both surfaces (shared and copied), menus, a key, a title, quitting, the clipboard")
        results.append("display buffers, plane lists and the cursor answer ENODEV without a screen; foreign buffers are refused")
        if not re.search(r"wsapp\.app: window server hello from an app: -1\b", out):
            fail("a window app was not refused the window server calls")
        results.append("a window app is refused (EPERM)")
        results.append("a program the server starts (fork and exec of the server's own path) is refused")

        if not g.wait(rb"bramble login: ", 60, 0):
            fail("no login prompt")
        g.send("root\r")
        time.sleep(0.3)
        g.send("root\r")
        if not g.wait(re.escape(at.PROMPT), 20, 0):
            fail("root could not log in over serial")
        g.check(f"{SERVER} probe", [f"refused {CALLS} of {CALLS} window server calls"], 0)
        results.append("root running the real server program from a shell is refused every call")
        g.check("cat /var/log/wsprobe.log", [f"refused {CALLS} of {CALLS} window server calls"], 0)
        results.append("another program started by launchd as root is refused every call")
        out = g.out.decode(errors="replace")
        if len(re.findall(r"windowserver: process (\d+) is serving windows", out)) != 1:
            fail("a probe became the window server")
        g.send("poweroff\r")
        g.wait(rb"shutdown: unmounted", 30, 0)
    finally:
        g.close()
    print("\nPASS: " + "; ".join(results))


if __name__ == "__main__":
    main()
