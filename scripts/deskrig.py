#!/usr/bin/env python3
"""One emulated Dell with a desktop, for tests that use an app the way a person does.

Desk(stick, kernel, cpio, out) boots a copy of the stick, and then:

    login()                 the serial console and the desktop, a USB mouse added
    ask(cmd)                a console command, its output; status in self.rc
    key(name), type(text)   the emulated USB keyboard
    click(x, y), move(x, y) the emulated USB mouse, in screen pixels
    shot(name)              the screen as (w, h, rgb), saved as a PNG when named
    find(img, colour, box)  how much of a box is one colour, and where
    speed()                 the lines of /proc/bramble/speed that say what core 0 did
    stop()

The scale and the pointer's gain are those of scripts/wyse-firefox-app-test.py. One emulator at a
time, through the shared slot tool.
"""
import importlib.util
import json
import math
import os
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

HERE = os.path.dirname(os.path.abspath(__file__))
sys.dont_write_bytecode = True


def load(name, file):
    spec = importlib.util.spec_from_file_location(name, os.path.join(HERE, file))
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


s2 = load("s2", "wyse-stage2-test.py")
fatput = load("fatput", "fatput.py")

PROMPT = r"root@bramble:[^\n]*# "
ANCH = r"(?:%s)?" % PROMPT
MOUSE_BIND = r"(?m)^\s*usb\d+-\S+: 0627:0001 mouse[^\r\n]*"
KEYS = {" ": "spc", "-": "minus", ".": "dot", "\n": "ret", "\t": "tab", "/": "slash", ":": "shift-semicolon",
        "=": "equal", "_": "shift-minus", "?": "shift-slash", "&": "shift-7", "+": "shift-equal", "@": "shift-2",
        "!": "shift-1", "(": "shift-9", ")": "shift-0", "%": "shift-5", "*": "shift-8", ",": "comma", ";": "semicolon"}


def png(w, h, px):
    def chunk(kind, data):
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data) & 0xFFFFFFFF)
    raw = b"".join(b"\0" + px[r * w * 3:(r + 1) * w * 3] for r in range(h))
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0)) + chunk(b"IDAT", zlib.compress(raw, 6)) + chunk(b"IEND", b"")


class Desk:
    def __init__(self, stick, kernel, cpio, out, smp=4, mem="2G"):
        self.work = tempfile.mkdtemp(prefix="deskrig-")
        self.out = out
        os.makedirs(out, exist_ok=True)
        self.text, self.shots, self.scale, self.cursor, self.mon, self.rc = "", 0, 1.0, (0, 0), None, 0
        self.log = open(os.path.join(out, "serial.log"), "wb")
        own = os.path.join(self.work, "stick.img")
        subprocess.run(["cp", "-c", stick, own], check=True)
        line = os.path.join(self.work, "cmdline.txt")
        with open(line, "w") as f:
            f.write("console\n")
        for src, name in ((kernel, "bramble-wyse.img"), (cpio, "bramble-firmware.cpio"), (line, "cmdline.txt")):
            try:
                fatput.remove(own, 2048, name)
            except Exception:
                pass  # the stick did not have it
            subprocess.run([sys.executable, "-I", os.path.join(HERE, "fatput.py"), own, "2048", src, name], check=True, stdout=subprocess.DEVNULL)
        shutil.copyfile(s2.OVMF_VARS, os.path.join(self.work, "ovmf-vars-0.fd"))
        for name, size in (("emmc-test.img", 64 << 20), ("sata-test.img", 128 << 20)):
            with open(os.path.join(self.work, name), "wb") as f:
                f.truncate(size)
        args, self.mon_path = s2.build_qemu_args(own, True, self.work, smp, mem, boot_index=0)
        self.qmp_path = os.path.join(self.work, "qmp.sock")
        self.proc = subprocess.Popen(args + ["-qmp", f"unix:{self.qmp_path},server,nowait"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        os.set_blocking(self.proc.stdin.fileno(), False)

    # ---- the console
    def pump(self, secs):
        fd, stop = self.proc.stdout.fileno(), time.monotonic() + secs
        while time.monotonic() < stop:
            if select.select([fd], [], [], 0.05)[0]:
                got = os.read(fd, 65536)
                if not got:
                    raise AssertionError("QEMU ended:\n" + self.text[-800:])
                s = s2.strip_ansi(got.decode("utf-8", "replace")).replace("\r", "")
                self.text += s
                self.log.write(s.encode())
                self.log.flush()

    def wait(self, rx, frm, secs, why="", must=True):
        stop = time.monotonic() + secs
        while True:
            m = re.search(rx, self.text[frm:])
            if m:
                return m
            if time.monotonic() > stop:
                break
            self.pump(0.2)
        if must:
            raise AssertionError(f"{why or rx}: not seen in {secs} s")
        return None

    def give(self, line):
        fd, left, stop = self.proc.stdin.fileno(), (line + "\r").encode(), time.monotonic() + 40
        while left:
            if time.monotonic() > stop:
                raise AssertionError(f"the console would not take {line[:40]!r}")
            if select.select([], [fd], [], 0.2)[1]:
                try:
                    left = left[os.write(fd, left):]
                except BlockingIOError:
                    pass

    def ask(self, cmd, secs=180):
        frm = len(self.text)
        self.give(cmd + "; echo rig-$?")
        m = self.wait(r"(?m)^rig-(\d+)", frm, secs, f"an answer to {cmd[:50]!r}")
        self.rc = int(m.group(1))
        out = self.text[frm:frm + m.start()].split("\n", 1)[-1]
        return re.sub(r"(?m)^net: eth0 .*\n", "", out)

    # ---- keyboard, mouse, screen
    def key(self, name, secs=0.15):
        s2.monitor_send(self.mon, "sendkey " + name)
        self.pump(secs)

    def type(self, chars, secs=0.07):
        for ch in chars:
            self.key(KEYS.get(ch, ("shift-" + ch.lower()) if ch.isupper() else ch), secs)

    def home(self):
        for _ in range(12):
            s2.monitor_send(self.mon, "mouse_move -900 -900")
            self.pump(0.04)
        self.cursor = (0, 0)
        self.pump(0.35)

    def move(self, x, y):
        # The guest lands a raw delta d at d * min(0.8 + 0.09 d, 3) * scale (src/cursor.rs), one
        # axis at a time here because a report that moves both takes its gain from the two.
        S = self.scale
        for axis, want in enumerate((x, y)):
            rem = want - self.cursor[axis]
            while abs(rem) > 1.0:
                dist = abs(rem)
                d = dist / (3.0 * S) if dist >= 3.0 * S * 24.44 else (-0.8 * S + math.sqrt(0.64 * S * S + 0.36 * S * dist)) / (0.18 * S)
                step = int(round(math.copysign(min(d, 40.0), rem)))
                if step == 0:
                    break
                s2.monitor_send(self.mon, "mouse_move %d %d" % ((step, 0) if axis == 0 else (0, step)))
                self.pump(0.015)
                rem -= math.copysign(max(min(abs(step) * (0.8 + 0.09 * abs(step)), 3.0 * abs(step)) * S, 1.0), step)
        self.cursor = (x, y)
        self.pump(0.2)

    def click(self, x, y, secs=0.8):
        self.home()
        self.move(x, y)
        s2.monitor_send(self.mon, "mouse_button 1")
        self.pump(0.06)
        s2.monitor_send(self.mon, "mouse_button 0")
        self.pump(secs)

    def shot(self, name=""):
        path = os.path.join(self.work, "shot.ppm")
        if os.path.exists(path):
            os.remove(path)
        self.pump(0.3)
        s2.monitor_send(self.mon, "screendump " + path)
        img = None
        for _ in range(50):
            self.pump(0.2)
            data = open(path, "rb").read() if os.path.exists(path) else b""
            m = re.match(rb"P6\s+(\d+)\s+(\d+)\s+255\s", data)
            if m and len(data) - m.end() >= int(m[1]) * int(m[2]) * 3:
                w, h = int(m[1]), int(m[2])
                img = (w, h, data[m.end():m.end() + w * h * 3])
                break
        if img is None:
            raise AssertionError("no screendump")
        if name:
            self.shots += 1
            path = os.path.join(self.out, "%02d-%s.png" % (self.shots, name))
            with open(path, "wb") as f:
                f.write(png(*img))
            print("    shot: " + path, flush=True)
        return img

    @staticmethod
    def find(img, colour, box=None, near=28, every=3):
        """(hits, samples, centre of the hits or None)"""
        w, h, px = img
        x0, y0, x1, y1 = box or (0, 0, w, h)
        n = hits = sx = sy = 0
        for y in range(max(0, y0), min(h, y1), every):
            for x in range(max(0, x0), min(w, x1), every):
                i = (y * w + x) * 3
                n += 1
                if all(abs(px[i + c] - colour[c]) <= near for c in range(3)):
                    hits, sx, sy = hits + 1, sx + x, sy + y
        return hits, n, (sx // hits, sy // hits) if hits else None

    # ---- the machine
    def login(self):
        self.wait("bramble login: ", 0, 480, "the login prompt")
        self.pump(4)
        self.give("root")
        self.wait(r"(?i)password", len(self.text) - 4, 60, "the password prompt")
        self.pump(2)
        self.give("root")
        self.wait(PROMPT, len(self.text) - 4, 120, "the shell prompt")
        if "uid=0(root)" not in self.ask("id"):
            raise AssertionError("the console ran no command")
        frm = len(self.text)
        self.give("desktop present")
        m = self.wait(ANCH + r"desktop: (\d+)x(\d+) at scale ([0-9.]+), ready in \d+ ms", frm, 300, "the desktop to come up")
        self.w, self.h, self.scale = int(m[1]), int(m[2]), float(m[3])
        self.mon = s2.monitor_connect(self.mon_path)
        if self.mon is None:
            raise AssertionError("no monitor socket")
        for _ in range(4):
            self.pump(5)
            frm = len(self.text)
            s2.send_usb(self.mon, "root\n")
            if self.wait(r"wayland: listening on", frm, 25, must=False):
                break
        else:
            raise AssertionError("the desktop login never took")
        self.pump(8)
        for _ in range(3):
            frm = len(self.text)
            self.hotplug({"driver": "usb-mouse", "id": "usbmouse", "bus": "xhci.0"})
            if self.wait(MOUSE_BIND, frm, 45, must=False):
                break
        else:
            raise AssertionError("the guest never bound the USB mouse")
        self.home()

    def hotplug(self, device):
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
            s.settimeout(10)
            s.connect(self.qmp_path)
            s.recv(65536)
            for msg in ({"execute": "qmp_capabilities"}, {"execute": "device_add", "arguments": device}):
                s.sendall(json.dumps(msg).encode() + b"\n")
                s.recv(65536)

    def window(self, title, frm, secs):
        return self.wait(ANCH + r"desktop: %s opened window (\d+) at (-?\d+) (-?\d+) (\d+)x(\d+)" % title, frm, secs, f"a window of {title}")

    def speed(self):
        keep = ("seconds", "wait_hist", "lag_hist", "cores", "core0_worst", "core0_idle")
        return [l for l in self.ask("cat /proc/bramble/speed", 120).splitlines() if l.startswith(keep)]

    def stop(self):
        try:
            s2.stop_qemu(self.proc, clean=False)
        finally:
            self.log.close()
            shutil.rmtree(self.work, ignore_errors=True)
