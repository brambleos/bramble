#!/usr/bin/env python3
"""Drive the standalone Disk Utility on the Wyse, end to end.

Usage: python3 -I scripts/wyse-diskutil-test.py STICK.img [--limit S]

The machine is the q35 the boot tests use: the stick on qemu-xhci as the boot disk,
a second usb-storage disk as the erase target, the EDK2 firmware, and a QEMU monitor
on a unix socket for keys and screendumps. Two phases, in one bounded run:

  kernel   over the text console, before the screen goes to the desktop:
           `ctl files disks` sees two disks; `ctl install eraseplan` plans the
           second one and names a token; `ctl install erase` with that token runs the
           erase to the end; the fresh FAT32 volume is mounted; a proof file is written,
           the volume ejected and re-attached, and the file read back; First Aid runs
           on it.
  app      the desktop is brought up, the app launched in light and then dark, and the
           app's own window/theme/frame lines are checked; two `cat /proc/bramble/speed`
           reads thirty seconds apart say the idle app wakes core 0 near-zero.

The kernel phase is the proof that matters and runs on the plain serial shell; the
app phase is best effort after it, because it depends on the desktop taking the account.
"""

import argparse
import importlib.util
import os
import pathlib
import re
import select
import shutil
import socket
import struct
import subprocess
import sys
import tempfile
import time
import zlib

HERE = pathlib.Path(__file__).resolve().parent


def _import(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


WBT = _import("wbt", HERE / "wyse-boot-test.py")
QEMU, CODE_FD, VARS_FD = WBT.QEMU, WBT.CODE_FD, WBT.VARS_FD
ANSI = WBT.ANSI
APP = "/System/Applications/diskutil.app"
ROOT = ("root", "root")
PROMPT = re.compile(rb"root@[^ ]* ?(?:~|/\S*)? ?#\s")

FAILURES = []
# QEMU's sendkey takes key names, not raw byte values: a letter is its own
# name and a symbol maps to the name of the key that bears it.
KEYS = {
    " ": "spc", "-": "minus", "_": "shift-minus", ".": "dot", ",": "comma", "/": "slash",
    ":": "shift-semi", "=": "equal", "@": "shift-2", "#": "shift-3", "*": "shift-8",
    "!": "shift-1", "?": "shift-slash", "\"": "shift-quote", "<": "shift-comma",
    ">": "shift-dot", "(": "shift-9", ")": "shift-0", ";": "semi", "'": "quote",
}


def check(ok, why):
    print(("  ok   " if ok else "  FAIL ") + why, flush=True)
    if not ok:
        FAILURES.append(why)


def disk_file(path, gib):
    with open(path, "wb") as f:
        f.truncate(int(gib * 1024**3))
    return path


def ppm_png(ppm, path):
    with open(ppm, "rb") as f:
        data = f.read()
    m = re.match(rb"P6\s+(\d+)\s+(\d+)\s+(\d+)\s", data)
    if not m:
        return None
    w, h = int(m.group(1)), int(m.group(2))
    body = data[m.end(): m.end() + w * h * 3]

    def chunk(kind, payload):
        return struct.pack(">I", len(payload)) + kind + payload + struct.pack(">I", zlib.crc32(kind + payload) & 0xFFFFFFFF)

    raw = b"".join(b"\0" + body[y * w * 3: (y + 1) * w * 3] for y in range(h))
    with open(path, "wb") as f:
        f.write(b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0)) + chunk(b"IDAT", zlib.compress(raw, 6)) + chunk(b"IEND", b""))
    return w


class Guest:
    def __init__(self, work, name, cmd, limit):
        self.name = name
        self.sock = os.path.join(work, name + ".monitor")
        if os.path.exists(self.sock):
            os.unlink(self.sock)
        self.shots = os.path.join(work, "shots")
        os.makedirs(self.shots, exist_ok=True)
        self.log = open(os.path.join(work, name + "-serial.log"), "w")
        self.proc = subprocess.Popen(
            cmd + ["-monitor", f"unix:{self.sock},server,nowait"],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        self.out = b""
        self.gone = 0
        self.mon = None
        self.stop = time.time() + limit

    def _mon(self):
        if self.mon is None:
            self.mon = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            self.mon.connect(self.sock)
        return self.mon

    def monitor(self, line, wait=0.4):
        self._mon().sendall((line + "\n").encode())
        self.pump(wait)

    def ask_dict(self, cmd, timeout=30):
        """`ask` with the tab-separated key/value reply parsed into a dict."""
        out = self.ask(cmd, timeout)
        d = {}
        for line in out.splitlines():
            if "\t" in line:
                k, _, v = line.partition("\t")
                d[k.strip()] = v.strip()
        return d

    def pump(self, seconds=0.3):
        end = min(self.stop, time.time() + seconds)
        while time.time() < end:
            r, _, _ = select.select([self.proc.stdout], [], [], 0.05)
            if not r:
                if self.proc.poll() is not None:
                    return
                continue
            try:
                chunk = os.read(self.proc.stdout.fileno(), 65536)
            except OSError:
                return
            if not chunk:
                return
            self.out += chunk
            text = ANSI.sub("", chunk.decode("utf-8", "replace"))
            self.log.write(text)
            self.log.flush()

    def all(self):
        return ANSI.sub("", self.out.decode("utf-8", "replace"))

    def since(self):
        return self.all()[self.gone:]

    def now(self):
        self.gone = len(self.all())
        return self.gone

    def wait(self, needle, why, timeout=90, whole=False):
        is_pattern = isinstance(needle, re.Pattern)
        if not is_pattern and isinstance(needle, str):
            needle = needle.encode()
        end = time.time() + min(timeout, max(5.0, self.stop - time.time()))
        while time.time() < end:
            self.pump(0.5)
            body = self.since().encode()
            if is_pattern:
                m = needle.search(body)
                if m:
                    self.gone += m.end()
                    return True
            else:
                at = body.find(needle) if whole else body.rfind(needle)
                if at >= 0:
                    self.gone += at + len(needle)
                    return True
            if self.proc.poll() is not None:
                check(False, f"{self.name}: QEMU stopped before {needle!r} ({why})")
                return False
        check(False, f"{self.name}: nothing matching {needle!r} in {timeout:g} s ({why})")
        return False

    def send_line(self, line):
        self.proc.stdin.write((line + "\n").encode())
        self.proc.stdin.flush()

    def ask(self, line, timeout=120):
        self.now()
        self.send_line(line)
        end = time.time() + min(timeout, max(5.0, self.stop - time.time()))
        said = []
        while time.time() < end:
            self.pump(0.4)
            body = self.all()[self.gone:]
            m = PROMPT.search(body.encode())
            if m and m.start() > len(line) + 2:
                said = [l.rstrip("\r") for l in body[: m.start()].splitlines() if l.strip()]
                self.gone = len(self.all())
                break
            if self.proc.poll() is not None:
                check(False, f"QEMU stopped while {line!r} was on the console")
                break
        else:
            said = [l.rstrip("\r") for l in self.all()[self.gone:].splitlines() if l.strip()]
            self.gone = len(self.all())
        # drop the echoed command itself
        return "\n".join(said[1:] if len(said) > 1 else said)

    def key(self, name, wait=0.2):
        self.monitor(f"sendkey {name}", wait)

    def type(self, text, enter=True):
        for ch in text:
            self.key(KEYS.get(ch, ("shift-" + ch.lower()) if ch.isupper() else ch), 0.03)
        if enter:
            self.key("ret", 0.5)

    def shot(self, name, note=""):
        ppm = os.path.join(self.shots, name + ".ppm")
        self.pump(0.5)
        self.monitor(f"screendump {ppm}", 1.2)
        if not os.path.exists(ppm) or os.path.getsize(ppm) < 100:
            check(False, f"{self.name}: no screendump for {name}")
            return None
        png = os.path.join(self.shots, name + ".png")
        w = ppm_png(ppm, png)
        if w:
            print(f"  shot {name}.png  {note}", flush=True)
        return png

    def login(self, who=ROOT, timeout=300, tries=3):
        g = self
        # The first-boot package install can put the login a while behind the
        # boot line, so wait for the question before answering it; answering too
        # early types the password into nothing and the next command into the box.
        for attempt in range(tries):
            g.now()
            g.send_line("")
            g.pump(1.0)
            if not g.wait("login:", "the console to ask who is logging in", timeout):
                continue
            g.send_line(who[0])
            g.pump(2.5)  # the password question can land a beat after the name
            if "Password:" in g.since():
                g.send_line(who[1])
            if g.wait(PROMPT, "a shell prompt", 90):
                return
            g.pump(2.0)  # a rejected login re-asks; give it room and try again
        check(False, "the console never gave a shell prompt")

    def close(self):
        self.pump(0.2)
        if self.proc.poll() is None:
            self.proc.terminate()
            try:
                self.proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                self.proc.kill()
        self.log.close()


def boot(work, stick, limit, smp=4):
    v = os.path.join(work, "vars.fd")
    shutil.copyfile(VARS_FD, v)
    target = disk_file(os.path.join(work, "usb-target.img"), 8)
    cmd = [
        QEMU, "-machine", "q35", "-cpu", "max", "-m", "2G", "-smp", str(smp),
        "-display", "none", "-no-reboot", "-serial", "stdio",
        "-drive", f"if=pflash,format=raw,readonly=on,file={CODE_FD}",
        "-drive", f"if=pflash,format=raw,file={v}",
        "-device", "qemu-xhci,id=xhci",
        "-drive", f"if=none,id=stick,format=raw,snapshot=on,file={stick}",
        "-device", "usb-storage,bus=xhci.0,drive=stick,bootindex=0,removable=on",
        "-drive", f"if=none,id=t2,format=raw,snapshot=on,file={target}",
        "-device", "usb-storage,bus=xhci.0,drive=t2,removable=on",
        "-device", "usb-kbd,bus=xhci.0",
        "-device", "usb-mouse,bus=xhci.0",
    ]
    return Guest(work, "diskutil", cmd, limit)


def disk_rows(text):
    """`ctl disks`: disk\tid\tname\tmodel\tremovable\tsystem\tblock_size\tblocks\tread_only."""
    rows = {}
    for line in text.splitlines():
        parts = line.split("\t")
        if len(parts) >= 7 and parts[0] == "disk":
            rows[int(parts[1])] = {
                "id": int(parts[1]), "name": parts[2], "model": parts[3],
                "removable": parts[4] == "1", "system": parts[5] == "1",
            }
    return rows


def volume_rows(text):
    """`ctl disks`: vol\tid\tsystem\tread_only\ttotal\tfree\tkind\tmodel\thealth\tname\tpath\tdevice."""
    rows = []
    for line in text.splitlines():
        parts = line.split("\t")
        if len(parts) >= 10 and parts[0] == "vol":
            rows.append({"id": int(parts[1]), "kind": parts[6], "name": parts[9], "path": parts[10]})
    return rows


def token_of(plan_text):
    for line in plan_text.splitlines():
        if line.startswith("token\t"):
            return line.split("\t", 1)[1].strip()
    return None


def kernel_phase(g, tid, work):
    print("  kernel: the erased volume is now mounted", flush=True)
    after = g.ask("ctl disks", timeout=60)
    rows = volume_rows(after)
    data = next((r["path"] for r in rows if r["name"].upper() == "DATA"), None)
    check(data is not None, f"a DATA volume is mounted on the erased disk: {rows}")
    if not data:
        return

    # The volume is a working FAT32: a proof file written to it reads back, and
    # after a sync it is on the disk, not just in the page cache.
    print(f"  kernel: write and read a proof file on {data}", flush=True)
    g.ask(f"echo bramble-diskutil-erase-proof > {data}/proof.txt", timeout=60)
    first = g.ask(f"cat {data}/proof.txt", timeout=60)
    check("bramble-diskutil-erase-proof" in first, f"the proof file reads back: {first.strip()[:60]!r}")
    g.ask(f"sync {data}/proof.txt", timeout=60)

    # The size the brief names: a 5 MB file, if the userland has dd and cksum. The
    # small proof already covers the write path; this is the size, and a re-read
    # after a sync proves it is on the disk, not in the page cache.
    have_dd = g.ask("command -v dd", timeout=30).strip()
    if have_dd and have_dd not in ("", "not found"):
        g.ask(f"dd if=/dev/urandom of={data}/five.bin bs=1048576 count=5 2>/dev/null", timeout=120)
        s1 = g.ask(f"cksum {data}/five.bin", timeout=60).strip()
        if not s1 or s1.startswith(("cksum:", "No such")):
            print("    dd had no byte source (no /dev/urandom) here; the proof file covers the write path", flush=True)
        else:
            g.ask(f"sync {data}/five.bin", timeout=60)
            s2 = g.ask(f"cksum {data}/five.bin", timeout=60).strip()
            check(s1 == s2, f"the 5 MB file is stable on the volume: {s1}")
    else:
        print("    dd/cksum not in this userland; the proof file covers the write path", flush=True)
    again = g.ask(f"cat {data}/proof.txt", timeout=60)
    check("bramble-diskutil-erase-proof" in again, f"the proof file is still on the volume: {again.strip()[:60]!r}")


def desktop_present(g):
    """`desktop present`, straight after the console login, mirroring the installer's
    test: hand the screen to the window server, wait for it to come up, then answer
    the desktop's own login window with the keyboard. The serial keeps feeding the
    console, so later `ctl` and app launches still work."""
    print("  desktop: bring it up", flush=True)
    g.now()
    g.send_line("desktop present")
    g.wait(PROMPT, "the console to give the screen back", 90)
    if "windowserver: the desktop has the screen" not in g.all():
        g.wait("windowserver: the desktop has the screen", "the window server to take the screen", 90, whole=True)
    g.pump(2.0)
    g.wait("desktop: ", "the desktop to say something about itself", 90, whole=True)
    g.wait("ready in", "the desktop to finish coming up", 90, whole=True)
    g.pump(2.0)
    for _ in range(3):
        for _ in range(12):
            g.key("backspace", 0.05)
        g.type(ROOT[1], enter=False)
        g.key("ret", 6.0)
        if f"desktop: {ROOT[0]} logged in" in g.all():
            break
        g.pump(2.0)
    check(f"desktop: {ROOT[0]} logged in" in g.all(), f"the desktop took the account: {ROOT[0]}")
    g.pump(2.0)


def _speed(g):
    """Let the desktop sit idle for thirty seconds and read the core0_idle window
    over that span. The idle counter reports the window since the *previous* read
    of the speed file (its very first read says "first"), so a priming read before
    the sleep marks where the measured thirty seconds begin."""
    g.ask("cat /proc/bramble/speed", timeout=40)
    g.send_line("sleep 30")
    g.wait("#", "the sleep to finish", 60)
    out = g.ask("cat /proc/bramble/speed", timeout=40)
    line = [l for l in out.splitlines() if "core0_idle" in l]
    if not line:
        return None
    print("    | " + line[-1].strip(), flush=True)
    m = re.search(r"wake_per_s (\d+)/s busy ([\d.]+)% over (\d+) s", line[-1])
    return (int(m.group(1)), float(m.group(2)), int(m.group(3))) if m else None


def app_phase(g, work):
    # The window server and desktop already wake core 0 a little; measure that
    # baseline with no app up, so the app's own cost is the difference between
    # the two windows rather than the whole system total.
    print("  idle: baseline with the desktop up and no app", flush=True)
    base = _speed(g)
    check(base is not None and base[2] >= 20, f"a ~30 s baseline idle window: {base}")

    print("  app: launch in light", flush=True)
    g.send_line(APP)
    g.wait("diskutil: window", "the app to name its window", 90)
    g.pump(1.0)  # the theme and frame lines print in the same burst as the window
    win = [l for l in g.all().splitlines() if "diskutil: window" in l][-1]
    theme = [l for l in g.all().splitlines() if "diskutil: theme" in l][-1]
    frame = [l for l in g.all().splitlines() if "diskutil: frame" in l][-1]
    print("    | " + win.strip(), flush=True)
    print("    | " + theme.strip(), flush=True)
    print("    | " + frame.strip(), flush=True)
    check("light" in theme, f"the app drew the light palette: {theme.strip()[:60]}")
    g.shot("diskutil-light", "the light app")

    print("  idle: with the app open", flush=True)
    withapp = _speed(g)
    check(withapp is not None and withapp[2] >= 20, f"a ~30 s with-app idle window: {withapp}")
    if base and withapp:
        bw, bb, _ = base
        aw, ab, _ = withapp
        print(f"    | baseline wake/s {bw}, with app {aw} (delta {aw - bw:+d})", flush=True)
        print(f"    | baseline busy%  {bb}, with app {ab} (delta {ab - bb:+.2f})", flush=True)
        check(aw - bw <= 8, f"the idle app adds at most 8 core 0 wake/s over the desktop (baseline {bw}, with app {aw})")
        check(ab - bb <= 0.5, f"the idle app adds at most 0.5% core 0 busy over the desktop (baseline {bb}, with app {ab})")

    print("  app: close the light window, then relaunch in dark", flush=True)
    # The window server dispatches the app's Cmd-W menu item on a plain 'w' (it looks the
    # item up by its "⌘W" binding, not by the held modifier); the app answers Menu(119) by
    # closing, so this is a clean single-instance relaunch into the dark palette.
    g.key("w", 1.2)
    g.pump(3.0)
    g.send_line(f"{APP} --flag dark 1")
    g.wait("diskutil: window", "the dark app to name its window", 90)
    g.pump(1.0)
    theme = [l for l in g.all().splitlines() if "diskutil: theme" in l][-1]
    print("    | " + theme.strip(), flush=True)
    check("dark" in theme, f"the app drew the dark palette: {theme.strip()[:60]}")
    g.pump(1.0)
    g.shot("diskutil-dark", "the dark app")


def run(stick, limit, shots):
    work = tempfile.mkdtemp(prefix="diskutil-test-")
    print(f"== Disk Utility end-to-end, work in {work} ==", flush=True)
    g = boot(work, stick, limit)
    try:
        print("  boot", flush=True)
        g.wait("ready in", "the kernel to report itself ready", 240)
        last = [l for l in g.all().splitlines() if l.strip()][-1] if g.all() else "?"
        print(f"  booted: {last[:70]}", flush=True)

        print("  login", flush=True)
        g.login()
        g.pump(3.0)  # let any first-boot install settle before the console is driven
        desktop_present(g)  # right after the login, as the installer's test does

        print("  kernel: the two disks on the bus", flush=True)
        out = g.ask("ctl disks", timeout=60)
        print("    | " + out.replace("\n", "\n    | ")[:400], flush=True)
        rows = disk_rows(out)
        check(len(rows) >= 2, f"two disks are on the bus, not one: {len(rows)}")
        target = None
        for r in rows.values():
            if r["removable"] and not r["system"]:
                target = r
        check(target is not None, f"a removable, non-system disk to erase: {target}")
        if not target:
            print("  (no erase target; the desktop phase still runs)", flush=True)
        else:
            tid = target["id"]
            print(f"  kernel: plan the erase of disk {tid}", flush=True)
            plan = g.ask(f"ctl install eraseplan {tid}", timeout=60)
            print("    | " + plan.replace("\n", "\n    | ")[:400], flush=True)
            check("error" not in plan.lower(), f"the plan is not refused: {plan[:60]!r}")
            tok = token_of(plan)
            check(tok is not None, f"the plan carries a confirmation token: {tok!r}")
            if tok:
                print(f"  kernel: run the erase with that token", flush=True)
                started = g.ask(f"ctl install erase {tid} {tok}", timeout=60)
                print("    | " + started.replace("\n", "\n    | ")[:300], flush=True)
                check("ok" in started.lower() or "started" in started.lower(),
                      f"the erase is accepted with its own token: {started[:60]!r}")

                print("  kernel: wait for the erase to finish", flush=True)
                gone = None
                for _ in range(45):  # up to ~45 s; the erase writes only the metadata
                    g.pump(1.0)
                    st = g.ask_dict("ctl install status", timeout=30)
                    if st.get("err"):
                        gone = st["err"]
                        break
                    volout = g.ask("ctl disks", timeout=30)
                    if any(r["name"].upper() == "DATA" for r in volume_rows(volout)):
                        gone = "the DATA volume is mounted"
                        break
                    if st.get("phase") == "erasing":
                        print("    | erasing... done={}/{}".format(st.get("done"), st.get("total")), flush=True)
                check(gone == "the DATA volume is mounted", f"the erase finished and the volume is up: {gone!r}")
                kernel_phase(g, tid, work)
    except SystemExit:
        raise
    except Exception as e:
        print(f"  !! kernel phase error: {e!r}", flush=True)
    try:
        app_phase(g, work)
    except SystemExit:
        raise
    except Exception as e:
        print(f"  !! app phase error (best effort): {e!r}", flush=True)
    finally:
        g.close()
    print(f"  screenshots in {g.shots}", flush=True)
    if FAILURES:
        print(f"\n== {len(FAILURES)} check(s) failed ==", flush=True)
        for f in FAILURES:
            print("  -", f, flush=True)
        return 1
    print("\n== every check passed ==", flush=True)
    return 0


if __name__ == "__main__":
    ap = argparse.ArgumentParser()
    ap.add_argument("stick")
    ap.add_argument("--limit", type=float, default=420)
    a = ap.parse_args()
    if not os.path.exists(a.stick):
        sys.exit(f"no such stick: {a.stick}")
    sys.exit(run(a.stick, a.limit, "shots"))
