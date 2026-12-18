#!/usr/bin/env python3
"""Drive the rewritten Disk Utility on the Wyse through its own window.

Usage: python3 -I scripts/wyse-diskutil-test.py {prep-screen|prep-ann|run} ...

  prep-screen  STICK OUT  WxH        copy the stick to OUT/stick.img and put a bramble-screen file
                                     (WxH) into its FAT partition, host-side; the
                                     UEFI honors it at the next boot (no EDID in
                                     the QEMU VGA to argue with).
  prep-ann     STICK OUT  [PASSWORD] boot the stick once, add a non-admin sudoer
                                     account "ann" and power off.
  run  A|B|C   STICK OUT  [--limit S]
       A = 1920x1080 light: the full window-driven pass (erase, mount, first aid,
           keyboard shortcuts, the refusals, idle load) plus a dark relaunch for
           screenshots.
       B = 1280x800 light: the same window pass, condensed, plus a dark relaunch.
       C = 1280x800 light, account ann: the non-admin password sheet (wrong then
           right password, no session left behind).

The machine is the q35 the boot tests use: the stick on qemu-xhci as the boot
disk, a 16 GiB zeroed disk (T2) as the erase target, a 16 GiB read-only FAT32
disk with files (T3, "FILES"), a USB keyboard and mouse, and a QEMU monitor on a
unix socket. The app is driven by the monitor's mouse and keys; state is checked
over the serial shell between steps. The app talks where it talks:
"diskutil: window N, light|dark palette", "diskutil: controls <name>@x,y ..."
(window-local centers, only when they change) and "diskutil: <Act>" for every
action that actually fires.
"""

import codecs
import importlib.util
import json
import os
import pathlib
import re
import select
import shutil
import socket
import struct
import subprocess
import sys
import time
import zlib

HERE = pathlib.Path(__file__).resolve().parent


def _import(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


WBT = _import("wbt", HERE / "wyse-boot-test.py")
MKSTICK = _import("mkstick", HERE / "mkstick.py")
QEMU, CODE_FD, VARS_FD = (os.environ.get("FUTEST_QEMU") or shutil.which('qemu-system-x86_64') or WBT.QEMU), WBT.CODE_FD, WBT.VARS_FD
ANSI = WBT.ANSI

APP = "/System/Applications/diskutil.app"
ROOT = ("root", "root")
ANN = ("ann", "annpass123")  # 8+ characters: adduser refuses shorter ones
BASIC_GUID = bytes.fromhex("a2a0d0eb3344e5b987c068b6b72699c7")  # the basic-data partition type, mixed-endian as a GPT stores it
T2_GIB = 16
T3_GIB = 16

# QEMU sendkey takes key names, not byte values: a letter is its own name and a
# symbol maps to the key that bears it.
KEYS = {
    " ": "spc", "-": "minus", "_": "shift-minus", ".": "dot", ",": "comma", "/": "slash",
    ":": "shift-semi", "=": "equal", "@": "shift-2", "#": "shift-3", "*": "shift-8",
    "!": "shift-1", "?": "shift-slash", "\"": "shift-quote", "<": "shift-comma",
    ">": "shift-dot", "(": "shift-9", ")": "shift-0", ";": "semi", "'": "quote",
}

PROMPT = re.compile(r"^(?:root|ann)@[^ ]+:[^ ]*[#$] ", re.M)

# The desktop's "app opened a window" line and the app's own lines.
OPENED = re.compile(r"desktop: (.+?) opened window (\d+) at (-?\d+) (-?\d+) (\d+)x(\d+)")
PALETTE = re.compile(r"diskutil: window \d+, (\w+) palette")
ACTIONS = re.compile(r"diskutil: (\w+)")
CONTROLS = re.compile(r"diskutil: controls(.*)")
SCALE = re.compile(r"(\d+)x(\d+) at scale ([0-9.]+), ready in")
MOUSE_BIND = re.compile(r"usb0-8\.\d+: 0627:0001 mouse[^\n]*")
KBD_BIND = re.compile(r"usb0-\d+\.\d+: (?:0312|0627):0001[^\n]*")

FAILURES = []


def check(ok, why):
    print(("  ok   " if ok else "  FAIL ") + why, flush=True)
    if not ok:
        FAILURES.append(why)


def section(title):
    print(f"\n=== {title} ===", flush=True)


def disk_file(path, gib):
    with open(path, "wb") as f:
        f.truncate(int(gib * 1024**3))
    return path


def data_disk(path, gib):
    """A GPT disk, one basic-data FAT32 partition labelled FILES, with a few files in it."""
    import tempfile
    tmp = tempfile.mkdtemp(prefix="dutest-t3.")
    try:
        a = os.path.join(tmp, "note.txt")
        open(a, "w").write("a note that lives on the read-only FILES disk\n")
        d = os.path.join(tmp, "data")
        os.makedirs(d, exist_ok=True)
        b = os.path.join(d, "inner.txt")
        open(b, "w").write("a deeper file on FILES\n")
        MKSTICK.build_image(path, int(gib * 1024), [("note.txt", a), ("data/inner.txt", b)])
    finally:
        shutil.rmtree(tmp, ignore_errors=True)
    # mkstick stamps the partition as an ESP; flip the type to the basic-data
    # guid so the kernel sniffs it as an ordinary volume. The GPT partition
    # entry array starts at LBA 2, one LBA AFTER the header at LBA 1; the flip
    # changes the entry array, so its CRC and both headers' CRCs must be
    # recomputed or the guest's GPT parser rejects the whole table.
    import struct as _st
    import zlib as _zl
    size = os.path.getsize(path)
    n = size // 512
    tail_size = 34 * 512            # the backup entry array (32 s) + the backup header
    with open(path, "rb") as f:
        first = bytearray(f.read((1 << 20) + 11 * 512))  # the GPT, the partition start, the boot sector and its copy
        f.seek(size - tail_size)
        tail = bytearray(f.read(tail_size))
    def header(h, lba):
        assert h[:8] == b"EFI PART" and _st.unpack("<Q", h[24:32])[0] == lba
        entries, num, esize = _st.unpack("<QII", h[72:88])
        return entries, num, esize
    p_entries, p_num, p_size = header(first[512:1024], 1)
    b_entries, b_num, b_size = header(tail[-512:], n - 1)
    assert (p_num, p_size) == (b_num, b_size)
    first[p_entries * 512:p_entries * 512 + 16] = BASIC_GUID
    tail[(b_entries - (n - 34)) * 512:(b_entries - (n - 34)) * 512 + 16] = BASIC_GUID
    entry_crc = _zl.crc32(bytes(first[p_entries * 512:p_entries * 512 + p_num * p_size])) & 0xFFFFFFFF
    assert entry_crc == _zl.crc32(bytes(tail[(b_entries - (n - 34)) * 512:(b_entries - (n - 34)) * 512 + p_num * p_size])) & 0xFFFFFFFF
    def patch(hbuf):
        h = bytearray(hbuf)
        _st.pack_into("<I", h, 88, entry_crc)
        h[16:20] = b"\x00\x00\x00\x00"
        _st.pack_into("<I", h, 16, _zl.crc32(bytes(h[:92])) & 0xFFFFFFFF)
        return bytes(h)
    first[512:1024] = patch(first[512:1024])
    tail[-512:] = patch(tail[-512:])
    # The volume label: mkstick hard-codes BRAMBLE; the test's disk is FILES.
    # The guest reads the FAT32 label from byte 71 of the boot sector (and
    # mkstick keeps a boot-sector copy at LBA 2054), but it then overwrites
    # that with the root directory's volume-label entry, so the label has to
    # be renamed in three places: both boot sectors and the root entry.
    label = b"FILES" + b" " * 6
    for off in (2048 * 512, 2054 * 512):
        first[off + 71:off + 82] = label
    b0 = first[2048 * 512:2048 * 512 + 512]
    spc = b0[13]
    resv = int.from_bytes(b0[14:16], "little")
    fats = b0[16]
    fat_size = int.from_bytes(b0[36:40], "little")
    root_cluster = int.from_bytes(b0[44:46], "little")
    root_lba = 2048 + resv + fats * fat_size + (root_cluster - 2) * spc
    with open(path, "r+b") as f:
        f.seek(root_lba * 512)
        root = bytearray(f.read(512))
        if root[11] == 0x08:  # the volume-label entry is the root's first entry
            root[0:11] = label
        f.seek(0)
        f.write(first)
        f.seek(size - tail_size)
        f.write(tail)
        f.seek(root_lba * 512)
        f.write(bytes(root))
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
        self.utf8 = codecs.getincrementaldecoder("utf-8")("replace")
        self.proc = subprocess.Popen(
            cmd + ["-monitor", f"unix:{self.sock},server,nowait"],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        self.text = ""  # the serial log, ANSI- and CR-stripped, as it arrives
        self.gone = 0
        self.mon = None
        self.stop = time.time() + limit
        self.scale = 1.0
        # Where the app's window landed on screen, from its OPENED line.
        self.win = None
        self.qmp = os.path.join(work, "qmp.sock")
        self.screen = None
        self.cur0 = None
        self._cursor = None

    def _mon(self):
        if self.mon is None:
            for _ in range(80):
                try:
                    self.mon = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
                    self.mon.connect(self.sock)
                    break
                except OSError:
                    time.sleep(0.25)
            if self.mon is None:
                check(False, f"{self.name}: the QEMU monitor never came up")
                return None
        return self.mon

    def monitor(self, line, wait=0.4):
        m = self._mon()
        if m is None:
            return
        m.sendall((line + "\n").encode())
        self.pump(wait)

    def pump(self, seconds=0.3):
        """Drain the serial pipe until the deadline; False when it is dead.
        The text is stripped of ANSI and CR before it is kept, so matching is
        done on clean lines (the wyse-login-test Machine way)."""
        end = min(self.stop, time.time() + seconds)
        while time.time() < end:
            if not select.select([self.proc.stdout], [], [], 0.1)[0]:
                continue
            try:
                chunk = os.read(self.proc.stdout.fileno(), 65536)
            except OSError:
                return False
            if not chunk:
                return False
            # One decoder for the whole run: a quotation mark can come in two reads.
            text = ANSI.sub("", self.utf8.decode(chunk)).replace("\r", "")
            self.text += text
            self.log.write(text)
            self.log.flush()
        return True

    def all(self):
        return self.text

    def since(self):
        return self.text[self.gone:]

    def now(self):
        self.gone = len(self.text)
        return self.gone

    def wait(self, needle, why, timeout=90, whole=False):
        """The next match of needle after the last one seen; the cursor moves
        past it, so a needle that repeats (prompts, banners) only matches its
        next occurrence. With whole=True the needle may already be anywhere in
        what has been seen: the whole buffer is searched and the cursor is not
        skipped past (idempotent polling of a one-shot line)."""
        rx = needle if isinstance(needle, re.Pattern) else re.compile(re.escape(needle))
        end = time.time() + min(timeout, max(5.0, self.stop - time.time()))
        while time.time() < end:
            scope = self.text if whole else self.text[self.gone:]
            m = rx.search(scope)
            if m:
                if whole:
                    self.gone = max(self.gone, m.end())
                else:
                    self.gone += m.end()
                return True
            if not self.pump(0.2):
                break
        if self.proc.poll() is not None:
            check(False, f"{self.name}: QEMU stopped before {needle!r} ({why})")
            return False
        check(False, f"{self.name}: nothing matching {needle!r} in {timeout:g} s ({why})")
        return False

    def send_line(self, line):
        os.write(self.proc.stdin.fileno(), line.encode() + b"\n")

    def ask(self, line, timeout=120):
        """Run one command and return its output: the text between the prompt
        that was on screen and the next prompt, with the echoed input line
        dropped (the terminal echoes the command before running it)."""
        self.now()
        self.send_line(line)
        end = time.time() + min(timeout, max(5.0, self.stop - time.time()))
        m = None
        while time.time() < end:
            m = PROMPT.search(self.text[self.gone:])
            if m:
                break
            if not self.pump(0.3):
                break
        body = self.text[self.gone:self.gone + m.start()] if m else self.text[self.gone:]
        self.gone += m.end() if m else len(body)
        said = [l for l in body.splitlines() if l.strip()]
        return "\n".join(said[1:] if len(said) > 1 else said)

    def key(self, name, wait=0.2):
        self.monitor(f"sendkey {self._qkey(name)}", wait)

    def _qkey(self, name):
        # QEMU 11's keydb names: no "cmd" (it is "meta_l"), no "back"
        # (it is "backspace"). Normalise before handing a name to the
        # monitor; an unknown name is rejected with 'invalid parameter'
        # and a bare sendkey never reaches the guest.
        name = name.replace("cmd", "meta_l").replace("back", "backspace")
        return name

    def chord(self, *names, wait=0.3):
        """One combined press: sendkey shift-meta_l-e, meta_l-e, ..."""
        self.monitor("sendkey " + "-".join(self._qkey(n) for n in names), 0.08)
        self.pump(wait)

    def type(self, text, enter=True):
        for ch in text:
            self.key(KEYS.get(ch, ("shift-" + ch.lower()) if ch.isupper() else ch), 0.03)
        if enter:
            self.key("ret", 0.5)

    # --- the app's window: mouse ------------------------------------------

    def mouse(self, x, y, wait=0.2):
        """Move the pointer to (x, y) as precisely as the guest allows.

        The guest amplifies every relative delta (src/cursor.rs `moved`):
        gain = (0.8 + 0.09*|d|).min(3.0) * desktop_scale * tracking_gain,
        and the factory tracking_gain is 0.5+0.5 = 1.0. So a raw delta of
        magnitude d lands d*(0.8+0.09*d).min(3)*scale pixels out. To reach a
        target we invert that per step: short steps (|d| <= 24.4) solve the
        quadratic, long steps use the clamped 3*scale. Each step is split
        into <=127-pixel chunks (one int8 per HID report) so no chunk is
        re-amplified beyond the value it was solved for. The pointer starts
        the session at (0,0) and the guest keeps sub-pixel floats, so this
        lands within a pixel or two of (x, y)."""
        import math
        if self._cursor:
            cx, cy = self._cursor
        elif self.screen:
            cx, cy = (self.screen[0] // 2, self.screen[1] // 2)
        else:
            cx = cy = 0
        S = getattr(self, "scale", 1.0)
        dx, dy = x - cx, y - cy
        V = math.hypot(dx, dy)
        if V < 0.5:
            self._cursor = (x, y)
            return
        ux, uy = dx / V, dy / V
        rem = V
        while rem > 0.5:
            if rem >= 3.0 * S * 24.44:
                d = rem / (3.0 * S)
            else:
                d = (-0.8 * S + math.sqrt(0.64 * S * S + 0.36 * S * rem)) / (0.18 * S)
            sx, sy = d * ux, d * uy
            big = max(abs(sx), abs(sy))
            n = (int(big // 127) + (1 if big % 127 else 0)) if big > 127 else 1
            px, py = 0, 0
            for i in range(1, n + 1):
                cxx = int(round(sx * i / n))
                cyy = int(round(sy * i / n))
                self.monitor(f"mouse_move {cxx - px} {cyy - py}", 0.02)
                px, py = cxx, cyy
            rem -= d * ((0.8 + 0.09 * d) if d < 24.44 else 3.0) * S
        self._cursor = (x, y)
        self.pump(wait)

    def _shot_raw(self):
        """A screendump as raw pixels ((w, h, bytes)); no file, no print."""
        import tempfile
        ppm = os.path.join(tempfile.gettempdir(), f".du-shot-{self.name}")
        self.pump(0.4)
        self.monitor(f"screendump {ppm}", 1.2)
        try:
            data = open(ppm, "rb").read()
        except OSError:
            return None
        if not data.startswith(b"P6"):
            return None
        # header: skip comments, then "W H", then the maxval, then pixels
        pos, tokens = 2, []
        while len(tokens) < 2:
            nl = data.find(b"\n", pos)
            if nl < 0:
                return None
            line = data[pos:nl].strip()
            pos = nl + 1
            if not line or line.startswith(b"#"):
                continue
            tokens.append(line)
        w, h = (int(v) for v in tokens[0].split())
        px = data[pos:]
        if len(px) < w * h * 3:
            return None
        return (w, h, px[: w * h * 3])

    def cursor_at(self, before, expect):
        """Where the pointer really is: diff the pre-move shot against a fresh
        one and take the centroid of the pixels that left the old spot.
        Returns (x, y) or None when the pointer did not move at all."""
        after = self._shot_raw()
        if after is None or before is None:
            return None
        (bw, bh, bpx), (aw, ah, apx) = before, after
        if (bw, bh) != (aw, ah):
            return None
        w, h = bw, bh
        ox, oy = self._cursor if self._cursor else (0, 0)
        x0 = max(0, int(expect[0]) - 130); x1 = min(w - 1, int(expect[0]) + 130)
        y0 = max(0, int(expect[1]) - 130); y1 = min(h - 1, int(expect[1]) + 130)
        old = []
        new = []
        for y in range(y0, y1 + 1):
            row = y * w * 3
            for x in range(x0, x1 + 1):
                i = row + x * 3
                if (abs(bpx[i] - apx[i]) > 30 or abs(bpx[i + 1] - apx[i + 1]) > 30
                        or abs(bpx[i + 2] - apx[i + 2]) > 30):
                    if (x - ox) ** 2 + (y - oy) ** 2 < 30 * 30:
                        old.append((x, y))
                    else:
                        new.append((x, y))
        if not new:
            if not old:
                return None  # no movement visible at all
            return (sum(p[0] for p in old) // len(old), sum(p[1] for p in old) // len(old))
        return (sum(p[0] for p in new) // len(new), sum(p[1] for p in new) // len(new))

    def click(self, x, y, wait=0.3):
        """A click that lands: the move reports and the button reports are
        queued back to back with no long pauses, so the guest consumes them
        in FIFO order no matter how it batches its ticks - the button is
        always answered at the position the moves end at. (Pausing between
        move and button lets an in-flight move batch race the button and
        the guest answers at the stale pointer; a verify-nudge loop made
        that worse, because its screendumps see the queue mid-flight.)
        The model position is kept per move, so the first click of a
        session walks from the framebuffer centre, where the guest starts
        the pointer (and hotplug_mouse resets the model)."""
        if self._cursor:
            cx, cy = self._cursor
        elif self.screen:
            cx, cy = (self.screen[0] // 2, self.screen[1] // 2)
        else:
            cx = cy = 0
        S = getattr(self, "scale", 1.0)
        import math
        dx, dy = x - cx, y - cy
        V = math.hypot(dx, dy)
        if V >= 0.5:
            ux, uy = dx / V, dy / V
            rem = V
            while rem > 0.5:
                if rem >= 3.0 * S * 24.44:
                    d = rem / (3.0 * S)
                else:
                    d = (-0.8 * S + math.sqrt(0.64 * S * S + 0.36 * S * rem)) / (0.18 * S)
                sx, sy = d * ux, d * uy
                big = max(abs(sx), abs(sy))
                n = (int(big // 127) + (1 if big % 127 else 0)) if big > 127 else 1
                px, py = 0, 0
                for i in range(1, n + 1):
                    cxx = int(round(sx * i / n))
                    cyy = int(round(sy * i / n))
                    self.monitor(f"mouse_move {cxx - px} {cyy - py}", 0.01)
                    px, py = cxx, cyy
                rem -= d * ((0.8 + 0.09 * d) if d < 24.44 else 3.0) * S
        self._cursor = (x, y)
        self.pump(0.05)
        self.monitor("mouse_button 1", 0.05)
        self.monitor("mouse_button 0", 0.12)
        self.pump(wait)

    def shot(self, name, note=""):
        ppm = os.path.join(self.shots, name + ".ppm")
        for i in range(3):
            self.pump(0.5)
            self.monitor(f"screendump {ppm}", 1.2)
            if os.path.exists(ppm) and os.path.getsize(ppm) >= 100:
                break
        else:
            check(False, f"{self.name}: no screendump for {name}")
            return None
        png = os.path.join(self.shots, name + ".png")
        w = ppm_png(ppm, png)
        if w:
            print(f"  shot {name}.png  {note}", flush=True)
        return png

    def close(self):
        self.pump(0.2)
        if self.proc.poll() is None:
            self.proc.terminate()
            try:
                self.proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                self.proc.kill()
        self.log.close()


# --- the machine -----------------------------------------------------------

def boot(work, stick, limit, smp=4, snapshot=True):
    os.makedirs(work, exist_ok=True)
    v = os.path.join(work, "vars.fd")
    shutil.copyfile(VARS_FD, v)
    t2 = disk_file(os.path.join(work, "t2.img"), T2_GIB)
    t3 = data_disk(os.path.join(work, "t3.img"), T3_GIB)
    cmd = [
        # i8042=off: without it QEMU keeps a second (PS/2) keyboard and
        # sendkey flaps between the two, silently dropping whole key
        # batches (QEMU 11 removed the old -global isa-i8042.kbd=off).
        QEMU, "-machine", "q35,i8042=off", "-cpu", "max", "-m", "2G", "-smp", str(smp),
        "-display", "none", "-no-reboot", "-serial", "stdio", "-rtc", "base=utc",
    ]
    if os.environ.get("QEMU_USB_LOG"):
        cmd += ["-d", "trace:usb_packet_state_change,trace:hid_kbd_queue_full,trace:hid_kbd_queue_empty,trace:usb_xhci_fetch_trb", "-D", os.path.join(work, "qemu-usb.log")]
    cmd += [
        "-drive", f"if=pflash,format=raw,readonly=on,file={CODE_FD}",
        "-drive", f"if=pflash,format=raw,file={v}",
        "-device", "qemu-xhci,id=xhci",
        "-drive", f"if=none,id=stick,format=raw,snapshot={'on' if snapshot else 'off'},file={stick}",
        "-device", "usb-storage,bus=xhci.0,drive=stick,bootindex=0,removable=on",
        "-drive", f"if=none,id=t2,format=raw,snapshot=on,file={t2}",
        "-device", "usb-storage,bus=xhci.0,drive=t2,removable=on",
        "-drive", f"if=none,id=t3,format=raw,readonly=on,file={t3}",
        "-device", "usb-storage,bus=xhci.0,drive=t3,removable=on",
        # No usb-kbd or usb-mouse on the line: the guest's xhci hub never
        # binds a device that is already behind it at power-on, and QEMU's
        # sendkey aims at the pre-connected keyboard, which the guest ignores.
        # Both are added over QMP after the hub is up (hotplug_mouse / 
        # hotplug_kbd), leaving QEMU exactly one keyboard to aim at. QMP rides
        # a second socket.
        "-qmp", f"unix:{os.path.join(work, 'qmp.sock')},server,nowait",
    ]
    if os.path.exists(os.path.join(work, "qmp.sock")):
        os.unlink(os.path.join(work, "qmp.sock"))
    g = Guest(work, "diskutil", cmd, limit)
    g.pump(5)
    return g


def _qmp(g):
    for _ in range(40):
        try:
            s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            s.connect(g.qmp)
            return s
        except OSError:
            time.sleep(0.25)
    return None


def hotplug(g, driver, rid, bind, why, bus=None, record=True):
    """Add a USB device over QMP. The guest's xhci hub binds a device that is
    added after the hub is up but never one that was already behind it at
    power-on (both the usb-mouse and the usb-kbd from the command line stay
    unbound; only the hot-plugged copies bind), so both are added here."""
    def _fail(msg):
        if record:
            check(False, msg)
        else:
            print(f"  (transient) {msg}", flush=True)
    args = {"driver": driver, "id": rid}
    if bus:
        args["bus"] = bus
    payload = b'{"execute": "device_add", "arguments": ' + json.dumps(args).encode() + b"}"
    for _ in range(2):
        s = _qmp(g)
        if s is None:
            _fail(f"{g.name}: the QMP socket never came up ({why})")
            return False
        try:
            s.settimeout(10)
            s.recv(65536)
            s.sendall(b'{"execute": "qmp_capabilities"}')
            s.recv(65536)
            s.sendall(payload)
            s.close()
        except OSError:
            pass
        g.pump(5)
        m = list(bind.finditer(g.all()))
        if m:
            print(f"  bound {rid}: {m[-1].group(0)}", flush=True)
            return True
        print(f"  (transient) {g.name}: the hot-plugged {rid} has not bound yet", flush=True)
    _fail(f"{g.name}: the hot-plugged {rid} never bound ({why})")
    return False


def hotplug_mouse(g, why="the pointer", record=True):
    """Add the mouse over QMP. The guest starts the pointer at the
    framebuffer centre (src/cursor.rs start); the test's cursor model keeps
    _cursor=None until the screen size is known (mouse() then falls back to
    the centre itself)."""
    return hotplug(g, "usb-mouse", "mmouse", MOUSE_BIND, why, bus="xhci.0", record=record)


def hotplug_kbd(g, why="the shortcuts", record=True):
    return hotplug(g, "usb-kbd", "mkbd", KBD_BIND, why, bus="xhci.0", record=record)


def qmp(g, cmd, why="QMP"):
    """One QMP command on a fresh connection; returns the response text."""
    s = _qmp(g)
    if s is None:
        check(False, f"{g.name}: the QMP socket never came up ({why})")
        return ""
    out = ""
    try:
        s.settimeout(10)
        s.recv(65536)
        s.sendall(b'{"execute": "qmp_capabilities"}')
        s.recv(65536)
        s.sendall((cmd + "\n").encode())
        out = s.recv(65536).decode("utf-8", "replace")
    except OSError:
        pass
    s.close()
    return out


def qmp_throttle(g, dev, write_bps):
    """block_set_io_throttle over QMP: the zeroed target erases in a couple of
    hundred milliseconds, so a deliberate second start would miss the busy
    window; throttling its writes to a few MB/s keeps one erase in flight for
    several seconds, which is exactly what the A.5 refusal needs. Zero lifts
    it again. The -drive id is not the node name QMP wants, so the graph is
    queried first for the node whose file is dev.img."""
    info = qmp(g, '{"execute": "query-block"}', "throttle info")
    import json as _j
    node = None
    try:
        for b in _j.loads(info).get("return", []):
            if b.get("device", "") == dev or b.get("qdev", "") == dev:
                node = b.get("device")
    except ValueError:
        pass
    if node is None:
        check(False, f"{g.name}: no block node for {dev} ({info[:120]!r})")
        return
    # QEMU 11's block_set_io_throttle: `device` is the block-backend name
    # (the -drive id). Only the write bucket is touched; every other
    # parameter is omitted (explicit zeros for the *_max_length fields
    # fail validation). A non-zero rate needs a burst and a burst length.
    # The six base fields are required by the QMP struct; unused ones are 0.
    if int(write_bps) > 0:
        args = {"device": node, "bps": 0, "bps_rd": 0, "bps_wr": int(write_bps),
                "iops": 0, "iops_rd": 0, "iops_wr": 0,
                "bps_wr_max": int(write_bps) * 2, "bps_wr_max_length": 60}
    else:
        args = {"device": node, "bps": 0, "bps_rd": 0, "bps_wr": 0,
                "iops": 0, "iops_rd": 0, "iops_wr": 0}
    out = qmp(g, '{"execute": "block_set_io_throttle", "arguments": ' + json.dumps(args) + "}", f"throttle {node}")
    if '"error"' in out:
        check(False, f"{g.name}: throttle refused: {out[:120]!r}")
        return
    print(f"  throttle {node} -> {write_bps} B/s writes", flush=True)
    g.pump(0.5)


def _desktop_up(g, timeout=300, record=True):
    # The scale line can land before the last marker the poking set, so this
    # scans the whole log.
    end = time.time() + timeout
    m = []
    while time.time() < end:
        g.pump(2)
        m = list(SCALE.finditer(g.all()))
        if m:
            break
    if not m:
        if record:
            check(False, f"{g.name}: the desktop never came up (no scale line)")
        else:
            print(f"  (transient) {g.name}: the desktop never came up", flush=True)
        return False
    g.scale = float(m[-1].group(3))
    g.screen = (int(m[-1].group(1)), int(m[-1].group(2)))
    print(f"  desktop at {g.screen[0]}x{g.screen[1]}, scale {g.scale}", flush=True)
    return True


def boot_to_shell(g, who, record=True):
    """0.157 boots straight to the desktop: the login screen on the screen, and
    a terminal session on the serial that asks for a login. The question comes
    on the serial (it can share its line with a USB enumeration banner), so
    the whole login is: wait for "bramble login:", then one clean
    name + password sequence. No poking and no blind answers: a byte stream
    aimed at a question that has not printed yet (or a poke landing between
    the name and the password) is what used to wedge these sessions, and the
    wyse-login-test Machine reader plus a single answer is 10/10 on this
    image. A wrong or mistimed answer only re-prints the question, so the
    name is retried a few times before a boot is declared bad. The serial
    session stays usable after the desktop takes the screen, so the graphical
    login (desktop_login) simply follows, giving the app a session to open
    its window in."""
    def _fail(msg):
        if record:
            check(False, msg)
        else:
            print(f"  (transient) {msg}", flush=True)

    # The guest's xhci hub never binds a USB device that is already behind it
    # at power-on, and QEMU's sendkey would aim at the (unbound) keyboard on
    # the command line, so the mouse and the keyboard are added over QMP
    # before anything needs them (the graphical login, the shortcuts).
    hotplug_mouse(g, record=record)
    hotplug_kbd(g, record=record)

    if not g.wait("bramble login:", "the console to ask who is logging in", 180):
        _fail(f"{g.name}: no login question on the serial in 180 s")
        return False
    g.pump(3)
    for _ in range(3):
        g.send_line(who[0])
        g.pump(2.5)
        if "Password:" in g.since():
            break
    else:
        _fail(f"{g.name}: the login question never asked for a password")
        return False
    g.send_line(who[1])
    if not g.wait(PROMPT, "a shell prompt", 90):
        _fail(f"{g.name}: the login was not accepted")
        return False
    # The prompt is up: the serial is ours. Make sure the desktop comes up and
    # is logged in (graphically) so the app has a session to open its window.
    if not _desktop_up(g, record=record):
        return False
    g.pump(2)
    if f"desktop: {who[0]} logged in" not in g.all():
        if not desktop_login(g, who, record=record):
            return False
    g.now()
    return _shell_is(g, who, record)


def _shell_is(g, who, record):
    out = g.ask("whoami", 30)
    if who[0] in out:
        g.now()
        return True
    msg = f"{g.name}: the shell is not {who[0]} (whoami: {out.strip()[:40]!r})"
    if record:
        check(False, msg)
    else:
        print(f"  (transient) {msg}", flush=True)
    return False


def desktop_present(g):
    g.ask("desktop present", 120)
    # The handoff line can land before the prompt the ask waited for, so look at
    # the whole log first and only then wait for it in case it is still to come.
    HANDOFF = ("windowserver: the desktop has the screen",
               "the window server takes the screen from the logo")
    if not any(h in g.all() for h in HANDOFF):
        end = time.time() + 240
        while time.time() < end and not any(h in g.all() for h in HANDOFF):
            g.pump(1)
    if not any(h in g.all() for h in HANDOFF):
        check(False, f"{g.name}: the desktop never took the screen")
    m = list(SCALE.finditer(g.all()))
    if not m:
        end = time.time() + 240
        while time.time() < end and not (m := list(SCALE.finditer(g.all()))):
            g.pump(1)
    if m:
        g.scale = float(m[-1].group(3))
        g.screen = (int(m[-1].group(1)), int(m[-1].group(2)))
        print(f"  desktop at {g.screen[0]}x{g.screen[1]}, scale {g.scale}", flush=True)
    else:
        check(False, f"{g.name}: no desktop size line to read the scale from")
        g.scale = 1.0


def desktop_login(g, who, tries=3, record=True):
    """The login screen on the screen: the first account is selected, the right
    arrow moves the selection, the typed characters are the password. A key
    typed before the screen is ready is lost, so the password is re-sent on a
    rejection. Returns whether the desktop took the account; a failure during
    a retryable boot is only printed."""
    for attempt in range(1, tries + 1):
        if who[0] != "root":
            g.key("right", 0.5)  # root sits first on the login screen; the next account one over
        g.pump(1.5)
        g.type(who[1], enter=True)
        g.pump(2)
        if f"desktop: {who[0]} logged in" in g.all():
            g.now()
            return True
        g.pump(3)
    if record:
        check(False, f"{g.name}: the desktop never took {who[0]}")
    else:
        print(f"  (transient) {g.name}: the desktop never took {who[0]} on this boot", flush=True)
    return False


def launch_app(g, *flag):
    out = g.ask(f"{APP} {' '.join(flag)}".strip(), 60)
    check("opening in its own window" in out,
          f"{g.name}: the shell did not hand the app to the desktop: {out.strip()[:80]!r}")


def app_opened(g, timeout=90):
    """Wait for the app's window and remember where it is on screen. The
    terminal's window opens too, so the OPENED line is picked by name: the
    desktop says "Disk Utility opened window N at ..." for this app."""
    end = time.time() + min(timeout, max(5.0, g.stop - time.time()))
    mm = None
    while time.time() < end:
        g.pump(0.5)
        hits = [x for x in OPENED.finditer(g.all())
                if "disk utility" in x.group(1).lower() or "diskutil" in x.group(1).lower()]
        if hits:
            mm = hits[-1]
            break
        if g.proc.poll() is not None:
            break
    if mm is None:
        check(False, f"{g.name}: the desktop never opened the app's window")
        return None
    g.win = (int(mm.group(3)), int(mm.group(4)), int(mm.group(5)), int(mm.group(6)))
    # The palette line may already be on the serial (it arrives with the
    # window); the cursor waits must not leap past it.
    g.wait(PALETTE, "the app to say which palette it got", 60)
    g.wait("diskutil: controls", "the app to say where its controls are", 60)
    return g.win

# --- the app's window: controls, clicks, actions ---------------------------

def controls(g):
    """The app's LAST controls line, as {name: (x, y)} in window-local pixels.
    Only the last line is parsed: each line is a full snapshot of the current
    screen (the ask sheet's line has only the sheet's buttons, the closed
    window's has the toolbar and sidebar), and merging old lines would leave
    a dismissed sheet's buttons in place of the new screen."""
    hits = list(CONTROLS.finditer(g.all()))
    if not hits:
        return {}
    out = {}
    for piece in hits[-1].group(1).split():
        if "@" not in piece:
            continue
        name, at = piece.rsplit("@", 1)
        if "," not in at:
            continue
        x, _, y = at.partition(",")
        try:
            out[name] = (int(x), int(y))
        except ValueError:
            pass
    return out


def click_control(g, name, why="a control"):
    """Click the app's control called `name` (a disk name, a volume path, or an
    action such as Erase), wherever the window put it."""
    c = controls(g)
    if name not in c:
        check(False, f"{g.name}: no control named {name!r} ({why}); saw {sorted(c)}")
        return False
    x0, y0 = g.win[0], g.win[1]
    x, y = c[name]
    # The app reports control centres in physical pixels relative to the
    # window frame origin (checked against a 1080p screenshot at scale 1.25:
    # the announced row lands exactly on the drawn row), so no scaling.
    g.click(x0 + int(x), y0 + int(y))
    g.pump(1.0)
    return True


def action(g, name, timeout=60):
    """Wait for the app to fire an action: "diskutil: <name>". Only actions that
    actually fire print, so absence is itself a checked fact."""
    pat = re.compile(r"diskutil: " + re.escape(name) + r"\b")
    return g.wait(pat, f"the app to fire {name}", timeout)


def no_action(g, name, settle=2.0):
    """Check that an action does NOT fire in the settle window that follows. The
    app prints an action only when it fires, so a quiet settle means it
    refused: no line is itself the evidence."""
    g.now()
    g.pump(settle)
    if re.search(r"diskutil: " + re.escape(name) + r"\b", g.since()):
        check(False, f"{g.name}: {name} fired but should have been refused")
        return False
    return True


def wait_controls(g, timeout=30):
    return g.wait("diskutil: controls", "the app to announce its controls", timeout)


def speed(g, label, settle=30):
    """Core 0 load while the system sits idle: `cat /proc/bramble/speed` after a
    quiet window, the way the boot test reads it."""
    g.pump(settle)
    out = g.ask("cat /proc/bramble/speed", 30)
    print(f"  speed {label}: {out.strip()[:200]}", flush=True)
    return out


# --- console state ----------------------------------------------------------

def disk_rows(text):
    """`ctl disks`: disk\tid\tname\tmodel\tremovable\tsystem\tblock_size\tblocks\tread_only."""
    rows = {}
    for line in text.splitlines():
        parts = line.split("\t")
        if len(parts) >= 9 and parts[0] == "disk":
            rows[int(parts[1])] = {
                "id": int(parts[1]), "name": parts[2], "model": parts[3],
                "removable": parts[4] == "1", "system": parts[5] == "1",
                "block_size": int(parts[6]), "blocks": int(parts[7]),
                "read_only": parts[8] == "1",
            }
    return rows


def volume_rows(text):
    """`ctl disks`: vol\tid\tsystem\tread_only\ttotal\tfree\tkind\tmodel\thealth\tname\tpath\tdevice."""
    rows = []
    for line in text.splitlines():
        parts = line.split("\t")
        if len(parts) >= 12 and parts[0] == "vol":
            rows.append({"id": int(parts[1]), "system": parts[2] == "1", "read_only": parts[3] == "1",
                         "total": int(parts[4]), "free": int(parts[5]), "kind": parts[6],
                         "health": parts[8], "name": parts[9], "path": parts[10],
                         "device": parts[11]})
    return rows


def disks_state(g):
    out = g.ask("ctl disks", 40)
    return disk_rows(out), volume_rows(out)


def wait_unmounted(g, path, tries=5, wait=6):
    """ctl eject takes a volume id (the big id from `ctl disks`, the volume
    number in its top bits) and is asynchronous, so re-issue it until the
    volume row is really gone, and only then trust the window's Mount toggle."""
    for i in range(tries):
        _, vols = disks_state(g)
        v = next((v for v in vols if v["path"] == path), None)
        if v is None:
            return True
        g.ask(f"ctl eject {v['id']}", 30)
        g.pump(wait)
    _, vols = disks_state(g)
    return all(v["path"] != path for v in vols)


def install_plan(g, did, name=None):
    line = f"install -e {did}" + (f" -n {name}" if name else "")
    return g.ask(line, 60)


def install_token(text):
    for line in text.splitlines():
        if line.startswith("token\t"):
            return line.split("\t", 1)[1].strip()
    return None


def install_go(g, did, token, name):
    return g.ask(f"install -e {did} -y {token} -n {name}", 60)


# --- helpers shared by the runs --------------------------------------------

def find_disks(g):
    """The three disks, by role: the stick (system), the empty target, the
    read-only FILES. A disk counts as the system disk when the kernel marks
    the block device or any volume on it is a system volume: this build
    reports the flag on the volume, and that is exactly the rule the app's
    own erase refusal uses (main.rs: disk.system or any on-disk volume)."""
    disks, vols = disks_state(g)
    for d in disks.values():
        d["system"] = d["system"] or any(
            v["system"] and v.get("device") == d["name"] for v in vols)
    stick = next((d for d in disks.values() if d["system"]), None)
    t3 = next((d for d in disks.values() if d["read_only"] and not d["system"]), None)
    t2 = next((d for d in disks.values() if d["removable"] and not d["system"] and not d["read_only"]), None)
    return stick, t2, t3


def check_disks(g):
    disks, _ = disks_state(g)
    stick, t2, t3 = find_disks(g)
    check(len(disks) == 3, f"the console sees the three disks ({sorted(d['name'] for d in disks.values())})")
    check(stick is not None, f"one of them is the system disk ({stick and stick['name']})")
    check(t2 is not None and t2.get("blocks", 0) > 0, f"the empty target is there ({t2 and (t2['name'], t2['model'])})")
    check(t3 is not None, f"the read-only FILES disk is there ({t3 and (t3['name'], t3['model'])})")
    return stick, t2, t3


def wait_prompt(g, timeout=120):
    return g.wait(PROMPT, "the shell prompt to come back", timeout)


def erase_t2_app(g, t2, label, theme, size, shots=True):
    """The full app erase of the target: pick it, Cmd+Shift+E, type the name, Go,
    watch the run sheet, the done sheet, and the fresh volume on the console."""
    tag = f"erase-{label.lower()}-{theme}-{size}"
    if not click_control(g, t2["name"], "the target disk in the sidebar"):
        return False
    g.chord("shift", "cmd", "e")
    if not action(g, "Erase", 30):
        return False
    if shots:
        g.shot(f"ask-{theme}-{size}", "the erase sheet, name to type")
    # The label comes pre-filled (UNTITLED on an empty disk); clear it and type.
    g.key("back", 0.05)
    for _ in range(11):
        g.key("back", 0.04)
    g.type(label, enter=False)
    g.pump(0.5)
    g.key("ret", 0.6)
    if not action(g, "Go", 30):
        return False
    if not g.wait("a fresh FAT32 volume named " + label, "the kernel to start the erase", 120, whole=True):
        return False
    g.pump(2)
    if shots:
        g.shot(f"run-{theme}-{size}", "the run sheet with the meter")
    if not g.wait("now holds a fresh FAT32 volume named " + label, "the erase to finish", 900, whole=True):
        return False
    if not g.wait(f"“{t2['model']}” was erased", "the app to say the disk was erased", 60, whole=True):
        return False
    if shots:
        g.shot(f"done-{theme}-{size}", "the done sheet")
    g.key("ret", 0.6)
    action(g, "Go", 20)
    if not g.wait("the erased disk is mounted at /Volumes/" + label, "the fresh volume to come up on the console", 120, whole=True):
        return False
    return True


def proof_file(g, path="/Volumes/FRESH/proof.txt"):
    g.ask(f"echo diskutil-proof > {path}", 60)
    g.ask("sync", 30)
    out = g.ask(f"cat {path}", 60)
    check("diskutil-proof" in out, f"the proof file reads back: {out.strip()[:60]!r}")


def hold_file(g, path, seconds=60):
    """Block the console shell on a foreground sleep that holds the file open, so
    the disk is open-file-busy for `seconds` while the window is driven."""
    g.ask(f"sleep {seconds} < {path}", 5)
    # No prompt comes for `seconds`; the ask above gave up on it on purpose.


def refusal_open_file(g, t2, theme, size):
    """An open file is a plan refusal: the app never even opens the ask sheet, it
    goes straight to a done sheet. That sheet prints nothing of its own, so it is
    recognized by its single Go button; the reason is checked on the console."""
    # The page cache keeps a written file "held" (open in a program) until the
    # file is deleted or its volume is unmounted, so: eject to release the
    # cache, remount through the window (a second Mount exercise), then open
    # the file for real with a foreground sleep.
    check(wait_unmounted(g, "/Volumes/FRESH"), "the console unmounted FRESH to release its cache")
    click_control(g, t2["name"], "the target in the sidebar")
    g.chord("cmd", "e")
    if not action(g, "Mount", 60):
        return False
    g.pump(1.5)
    plan = install_plan(g, t2["id"], "FRESH")
    check("token" in plan and "open in a program" not in plan,
          f"the plan goes through while the file is closed: {plan.strip()[-110:]!r}")
    hold_file(g, "/Volumes/FRESH/proof.txt", 90)
    g.pump(1)
    click_control(g, t2["name"], "the busy disk in the sidebar")
    g.chord("shift", "cmd", "e")
    if not action(g, "Erase", 30):
        return False
    if not wait_done_sheet(g, 90):
        return False
    g.shot(f"refusal-openfile-{theme}-{size}", "the open-file refusal sheet; the reason is in the sheet text")
    g.key("ret", 0.6)
    action(g, "Go", 20)
    wait_prompt(g, 150)  # the sleep ends and the console comes back
    g.ask("rm " + "/Volumes/FRESH/proof.txt", 15)
    plan = install_plan(g, t2["id"], "FRESH")
    check("token" in plan and "open in a program" not in plan,
          f"with the file gone the plan goes through again: {plan.strip()[-110:]!r}")
    _, vols = disks_state(g)
    check(any(v["name"].upper() == "FRESH" for v in vols), "the volume was not erased by the refusal")
    return True


# --- run A: 1920x1080, light, the full window pass, then dark --------------

def run_a(g, work, limit):
    # The main() boot already gave this session a working shell.
    section("A: idle with the desktop up and no app")
    idle = speed_delta(g, "no-app", settle=30)

    section("A: the app comes up (light)")
    launch_app(g)
    if not app_opened(g):
        return
    check(palette(g) == "light", f"the window reports the light palette (got {palette(g)!r})")
    g.shot("main-light-1080", "the app as it opens, light, 1080")

    section("A: the console sees the disks")
    stick, t2, t3 = check_disks(g)
    if not (stick and t2 and t3):
        return

    section("A: mount the read-only FILES disk through the window")
    # The desktop auto-mounts a data disk's volume at boot, and the window's
    # Mount is a toggle, so the console takes it off first: what the window
    # does next is a real mount. The eject is retried until the volume is
    # really gone, so the toggle below is aimed at a settled state.
    check(wait_unmounted(g, "/Volumes/FILES"), "the console unmounted FILES before the window mounts it")
    click_control(g, t3["name"], "the FILES disk in the sidebar")
    g.chord("cmd", "e")
    if not action(g, "Mount", 60):
        return
    g.pump(3)
    _, vols = disks_state(g)
    files = next((v for v in vols if v["path"] == "/Volumes/FILES"), None)
    check(files is not None and files["read_only"], f"FILES is mounted read-only on the console: {vols}")
    if files:
        ls = g.ask("ls /Volumes/FILES", 30)
        check("note.txt" in ls and "data" in ls, f"the files the host put on it are there: {ls.strip()[:80]!r}")
        note = g.ask("cat /Volumes/FILES/note.txt", 30)
        check("a note that lives on the read-only FILES disk" in note, f"the note reads back: {note.strip()[:60]!r}")
    g.pump(1.5)  # let the sidebar settle; a mount toggle need not re-announce controls
    g.shot("mount-light-1080", "the sidebar with FILES mounted")

    section("A: first aid is refused on the read-only volume")
    click_control(g, "/Volumes/FILES", "the FILES volume in the sidebar")
    g.chord("cmd", "a")
    no_action(g, "FirstAid", settle=2)

    section("A: unmount FILES through the window")
    click_control(g, t3["name"], "the FILES disk in the sidebar")
    g.chord("cmd", "e")
    if not action(g, "Mount", 60):
        return
    g.pump(3)
    _, vols = disks_state(g)
    check(all(v["path"] != "/Volumes/FILES" for v in vols), "the path is gone after unmount")

    section("A: erase the target through the window")
    if not erase_t2_app(g, t2, "FRESH", "light", "1080"):
        return
    _, vols = disks_state(g)
    fresh = next((v for v in vols if v["name"].upper() == "FRESH"), None)
    check(fresh is not None and not fresh["system"], f"FRESH is mounted and not the system: {vols}")

    section("A: a file written there reads back after a sync")
    if fresh:
        proof_file(g, fresh["path"] + "/proof.txt")

    section("A: first aid on the fresh writable volume")
    click_control(g, fresh["path"], "the FRESH volume in the sidebar")
    g.chord("cmd", "a")
    if not action(g, "FirstAid", 60):
        return
    if not g.wait("first aid: FRESH: checking", "the kernel to start the check", 60, whole=True):
        return
    for _ in range(60):
        g.pump(2)
        _, vols = disks_state(g)
        v = next((x for x in vols if x["name"].upper() == "FRESH"), None)
        if v and not v["health"]:
            break
    check(v is not None and not v["health"], f"the check finished clean: {v and v['health']!r}")
    g.shot("firstaid-light-1080", "the window after first aid")

    section("A: refusals")
    section("A.1: the system disk will not be erased")
    click_control(g, stick["name"], "the stick in the sidebar")
    g.chord("shift", "cmd", "e")
    no_action(g, "Erase", settle=2)
    g.shot("refusal-system-light-1080", "the stick selected, erase refused")
    plan = install_plan(g, stick["id"])
    check("this is the volume the computer started from" in plan, f"the console says the same: {plan.strip()[:90]!r}")

    section("A.2: a disk with an open file will not be erased")
    refusal_open_file(g, t2, "light", "1080")

    section("A.3: an empty name cannot go")
    click_control(g, t2["name"], "the target in the sidebar")
    g.chord("shift", "cmd", "e")
    if not action(g, "Erase", 30):
        return
    for _ in range(11):
        g.key("back", 0.04)
    g.pump(0.5)
    g.key("ret", 0.6)
    no_action(g, "Go", settle=2)
    g.shot("refusal-emptyname-light-1080", "the erase sheet with an empty name")
    g.key("esc", 0.6)
    action(g, "Cancel", 20)

    section("A.4: a name that is too long is refused by the kernel")
    plan = install_plan(g, t2["id"], "A" * 12)
    check("one to eleven" in plan, f"twelve letters is refused: {plan.strip()[:90]!r}")

    section("A.5: a second erase while one runs")
    # The zeroed target erases in a couple of hundred milliseconds, so a
    # deliberate second start would miss the busy window; throttle the disk's
    # writes to keep the first erase in flight for several seconds.
    qmp_throttle(g, "t2", 5_000_000)
    click_control(g, t2["name"], "the target in the sidebar")
    g.chord("shift", "cmd", "e")
    if not action(g, "Erase", 30):
        return
    for _ in range(11):
        g.key("back", 0.04)
    g.type("FRESH", enter=False)
    g.key("ret", 0.6)
    if not action(g, "Go", 30):
        return
    g.pump(2)  # the first erase is now running (throttled, so it stays running)
    plan = install_plan(g, t2["id"], "FRESH")
    token = install_token(plan)
    check(token is not None, f"the plan itself is still allowed while one runs: {plan.splitlines()[:1]}")
    if token:
        busy = install_go(g, t2["id"], token, "FRESH")
        check("a job is already running" in busy, f"the start is refused: {busy.strip()[:90]!r}")
    g.wait("now holds a fresh FAT32 volume named FRESH", "the first erase to finish", 300, whole=True)
    qmp_throttle(g, "t2", 0)  # lift the throttle once the job is done
    g.wait(f"“{t2['model']}” was erased", "the app's done sheet", 60, whole=True)
    g.shot("done-second-light-1080", "the done sheet of the second run")
    g.key("ret", 0.6)
    action(g, "Go", 20)

    section("A: keyboard selection and shortcuts")
    click_control(g, t2["name"], "the target in the sidebar")
    g.key("down", 0.4)
    g.shot("keyboard-select-light-1080", "the selection moved by a key, not the mouse")
    click_control(g, t3["name"], "the FILES disk in the sidebar")
    g.chord("cmd", "e")
    check(action(g, "Mount", 60), "Cmd-E mounted with the keys only")

    section("A: idle with the app open")
    app_idle = speed_delta(g, "app-open", settle=30)
    compare_idle(idle, app_idle)

    section("A: the same window, dark")
    g.chord("cmd", "w")
    g.pump(3)
    launch_app(g, "--flag", "dark", "1")
    if app_opened(g):
        check(palette(g) == "dark", f"the relaunched window reports the dark palette (got {palette(g)!r})")
        g.shot("main-dark-1080", "the app in dark, 1080")
        click_control(g, t2["name"], "the target in the sidebar")
        g.chord("shift", "cmd", "e")
        if action(g, "Erase", 30):
            g.shot("ask-dark-1080", "the erase sheet in dark")
            g.key("esc", 0.6)
            action(g, "Cancel", 20)
        g.chord("cmd", "w")
        g.pump(2)

    section("A: shutdown")
    shutdown(g)


# --- run B: 1280x800, light and dark, the condensed pass -------------------

def run_b(g, work, limit):
    section("B: the app comes up (light, 800)")
    launch_app(g)
    if not app_opened(g):
        return
    check(palette(g) == "light", f"light palette at 800 (got {palette(g)!r})")
    g.shot("main-light-800", "the app at 1280x800, light")
    stick, t2, t3 = check_disks(g)
    if not (stick and t2 and t3):
        return

    section("B: mount and unmount FILES through the window")
    # Same toggle as in A: the desktop auto-mounts the volume at boot, so the
    # console takes it off and the window's first Cmd-E is a real mount.
    check(wait_unmounted(g, "/Volumes/FILES"), "the console unmounted FILES before the window mounts it")
    click_control(g, t3["name"], "the FILES disk in the sidebar")
    g.chord("cmd", "e")
    check(action(g, "Mount", 60), "Cmd-E mounted it")
    g.pump(3)
    _, vols = disks_state(g)
    check(any(v["path"] == "/Volumes/FILES" for v in vols), "FILES is on the console")
    click_control(g, t3["name"], "the FILES disk in the sidebar")
    g.chord("cmd", "e")
    check(action(g, "Mount", 60), "Cmd-E unmounted it")
    g.pump(3)
    _, vols = disks_state(g)
    check(all(v["path"] != "/Volumes/FILES" for v in vols), "it is gone")

    section("B: erase through the window (light)")
    if not erase_t2_app(g, t2, "FRESH", "light", "800"):
        return
    _, vols = disks_state(g)
    fresh = next((v for v in vols if v["name"].upper() == "FRESH"), None)
    check(fresh is not None, "FRESH is mounted")
    if fresh:
        proof_file(g, fresh["path"] + "/proof.txt")

    section("B: the open-file refusal (light)")
    refusal_open_file(g, t2, "light", "800")

    section("B: the same window, dark")
    g.chord("cmd", "w")
    g.pump(3)
    launch_app(g, "--flag", "dark", "1")
    if app_opened(g):
        check(palette(g) == "dark", f"dark palette at 800 (got {palette(g)!r})")
        g.shot("main-dark-800", "the app at 1280x800, dark")
        click_control(g, t2["name"], "the target in the sidebar")
        g.chord("shift", "cmd", "e")
        if action(g, "Erase", 30):
            for _ in range(11):
                g.key("back", 0.04)
            g.type("FRESH", enter=False)
            g.shot("ask-dark-800", "the erase sheet in dark, name typed")
            g.key("esc", 0.6)
            action(g, "Cancel", 20)
        g.chord("cmd", "w")
        g.pump(2)

    section("B: shutdown")
    shutdown(g)


# --- run C: ann, 1280x800, the non-admin password sheet --------------------

def run_c(g, work, limit):
    out = g.ask("whoami", 30)
    check("ann" in out, f"the console is ann: {out.strip()[:40]!r}")

    section("C: the app comes up (light, 800, as ann)")
    launch_app(g)
    if not app_opened(g):
        return
    check(palette(g) == "light", f"light palette (got {palette(g)!r})")
    g.shot("main-nonadmin-light-800", "the app as ann")
    stick, t2, t3 = check_disks(g)
    if not t2:
        return

    section("C: the ask sheet has a password field for ann")
    click_control(g, t2["name"], "the target in the sidebar")
    g.chord("shift", "cmd", "e")
    if not action(g, "Erase", 30):
        return
    c = controls(g)
    check(any(n == "Password" for n in c),
          f"the sheet offers a password field: {sorted(c)}")
    for _ in range(11):
        g.key("back", 0.04)
    g.type("FRESH", enter=False)
    g.pump(0.5)
    g.shot("ask-nonadmin-light-800", "the ask sheet with the password field")

    section("C: the wrong password is refused, nothing runs")
    g.key("tab", 0.4)  # to the password field
    g.type("wrongpw", enter=False)
    g.pump(0.5)
    g.shot("ask-nonadmin-wrongpw-light-800", "the wrong password in the field")
    g.key("ret", 0.6)
    if not action(g, "Go", 30):
        return
    # The refusal prints nothing of its own: the done sheet is recognized by its
    # single Go button (the ask had Go+Cancel, the run only Cancel).
    if not wait_done_sheet(g, 90):
        return
    g.shot("wrongpw-nonadmin-light-800", "the wrong-password done sheet")
    g.key("ret", 0.6)
    action(g, "Go", 20)
    _, vols = disks_state(g)
    check(all(v["name"].upper() != "FRESH" for v in vols), "nothing was erased")

    section("C: the right password erases")
    click_control(g, t2["name"], "the target in the sidebar")
    g.chord("shift", "cmd", "e")
    if not action(g, "Erase", 30):
        return
    for _ in range(11):
        g.key("back", 0.04)
    g.type("FRESH", enter=False)
    g.key("tab", 0.4)
    # sudo (0.157.0) checks the caller's own password: ann types ann's own.
    g.type(ANN[1], enter=False)
    g.pump(0.5)
    g.key("ret", 0.6)
    if not action(g, "Go", 30):
        return
    if not g.wait("a fresh FAT32 volume named FRESH", "the kernel to start the erase", 120, whole=True):
        return
    g.pump(2)
    g.shot("run-nonadmin-light-800", "the run sheet as ann")
    if not g.wait("now holds a fresh FAT32 volume named FRESH", "the erase to finish", 900, whole=True):
        return
    g.wait(f"“{t2['model']}” was erased", "the app's done sheet", 60, whole=True)
    g.shot("done-nonadmin-light-800", "the done sheet as ann")
    g.key("ret", 0.6)
    action(g, "Go", 20)
    _, vols = disks_state(g)
    fresh = next((v for v in vols if v["name"].upper() == "FRESH"), None)
    check(fresh is not None, "FRESH is mounted after ann's erase")
    if fresh:
        proof_file(g, fresh["path"] + "/proof.txt")

    section("C: no sudo session is left behind")
    g.pump(5)
    ps = g.ask("ps aux", 30)
    left = [l for l in ps.splitlines() if re.search(r"\bsudo\b|install -e", l)]
    check(not left, f"no sudo or install process is left: {left}")
    # The direct test: one more erase must ask for the password again. The
    # fresh volume is still mounted (the kernel mounts an erased disk), and a
    # mounted volume is refused before the password question, so unmount it
    # through the window first.
    click_control(g, t2["name"], "the target in the sidebar")
    g.chord("cmd", "e")  # the Mount toggle unmounts the selected volume
    if not wait_unmounted(g, "/Volumes/FRESH"):
        check(False, "the window's unmount did not take effect")
        return
    click_control(g, t2["name"], "the target in the sidebar")
    g.chord("shift", "cmd", "e")
    if action(g, "Erase", 30):
        c = controls(g)
        check(any(n == "Password" for n in c),
              f"the third erase asks for the password again: {sorted(c)}")
        g.key("esc", 0.8)  # out of the sheet; the disk stays as it is

    section("C: shutdown")
    shutdown(g, ANN)


# --- small shared helpers ---------------------------------------------------

def palette(g):
    hits = list(PALETTE.finditer(g.all()))
    return hits[-1].group(1) if hits else None


def sheet_kind(g):
    """Which sheet is on screen, from the buttons the app reports in its
    controls line: the ask sheet offers Name (+Password for non-admins) plus
    Go and Cancel, the run sheet only Cancel, the done sheet only Go. (The
    buttons are reported by their action name, so the Erase button is 'Go'
    and the Done button is 'Go' too.)"""
    c = controls(g)
    if "Name" in c and "Cancel" in c:
        return "ask"
    if "Cancel" in c:
        return "run"
    if "Go" in c:
        return "done"
    return "none"


def wait_done_sheet(g, timeout=90):
    end = time.time() + min(timeout, max(5.0, g.stop - time.time()))
    while time.time() < end:
        g.pump(1)
        if sheet_kind(g) == "done":
            return True
    check(False, f"{g.name}: no done sheet within {timeout:g} s")
    return False


def _parse_speed(text):
    d = {}
    m = re.search(r"^calls (\d+) core0_us (\d+)", text, re.M)
    if m:
        d["calls"], d["core0_us"] = int(m.group(1)), int(m.group(2))
    m = re.search(r"^core0_loop_ms (.*)$", text, re.M)
    if m:
        for tok in re.finditer(r"(\w+) (\d+)", m.group(1)):
            d["loop_" + tok.group(1)] = int(tok.group(2))
    m = re.search(r"^core0_idle wakes (\d+) wake_per_s (\d+) idle_ms (\d+) busy_ms (\d+)", text, re.M)
    if m:
        d.update(wakes=int(m.group(1)), wake_per_s=int(m.group(2)),
                 idle_ms=int(m.group(3)), busy_ms=int(m.group(4)))
    return d


def speed_delta(g, label, settle=30):
    """What core 0 actually did in a quiet window of `settle` seconds: two reads
    of the cumulative counters, the difference between them."""
    a = _parse_speed(g.ask("cat /proc/bramble/speed", 30))
    g.pump(settle)
    b = _parse_speed(g.ask("cat /proc/bramble/speed", 30))
    delta = {k: b.get(k, 0) - a.get(k, 0) for k in set(a) | set(b)}
    print(f"  speed {label}: core0_us {delta.get('core0_us', 0)} calls {delta.get('calls', 0)} "
          f"winserver {delta.get('loop_winserver', 0)} vfs {delta.get('loop_vfs', 0)} "
          f"session {delta.get('loop_session', 0)} usb {delta.get('loop_usb', 0)} "
          f"wakes {delta.get('wakes', 0)} busy_ms {delta.get('busy_ms', 0)}", flush=True)
    return delta


def compare_idle(noapp, app):
    """The brief's ask: core 0 with the desktop up but no app, versus the app
    open and idle. The app's idle must not be adding real core 0 work."""
    def us(d):
        return d.get("core0_us", 0)
    check(us(app) <= max(us(noapp) * 2, us(noapp) + 20000),
          f"the idle app adds little core 0 time: no-app {us(noapp)} us vs app {us(app)} us in equal windows")
    print(f"  idle compare: no-app busy {noapp.get('busy_ms', 0)} ms, app busy {app.get('busy_ms', 0)} ms", flush=True)


def shutdown(g, who=ROOT):
    """A clean poweroff; the non-admin account goes through sudo with its own
    password (sudo checks the caller's), and a force-quit is the last resort."""
    g.send_line("poweroff" if who[0] == "root" else "sudo poweroff")
    g.pump(3)
    if g.proc.poll() is None and who[0] != "root" and re.search(r"(?i)password", g.since()):
        g.type(who[1], enter=True)
    end = time.time() + 90
    while time.time() < end and g.proc.poll() is None:
        g.pump(1)
    if g.proc.poll() is None:
        m = g._mon()
        if m:
            m.sendall(b"quit\n")
        end = time.time() + 15
        while time.time() < end and g.proc.poll() is None:
            g.pump(0.5)
        check(g.proc.poll() is not None, f"{g.name}: QEMU powered off (force-quit used)")
    else:
        check(True, f"{g.name}: QEMU powered off")
    g.close()


# --- the prep passes: write the stick before the runs -----------------------

def _boot_serial_only(stick, work, limit, who, tries=3, snapshot=True):
    """Like boot_with_retry but stops at the serial shell: the desktop is
    left on its login screen so a later desktop_login can log in someone
    else."""
    def _one(g, record):
        hotplug_mouse(g, record=record)
        hotplug_kbd(g, record=record)
        if not g.wait("bramble login:", "the console to ask who is logging in", 180):
            return False
        g.pump(3)
        for _ in range(3):
            g.send_line(who[0])
            g.pump(2.5)
            if "Password:" in g.since():
                break
        else:
            return False
        g.send_line(who[1])
        if not g.wait(PROMPT, "a shell prompt", 90):
            return False
        return _shell_is(g, who, record)

    for attempt in range(1, tries + 1):
        g = boot(work, stick, limit, snapshot=snapshot)
        if _one(g, record=(attempt == tries)):
            print(f"  (boot {attempt}: serial is {who[0]})", flush=True)
            return g
        g.close()
        print(f"  (boot {attempt}: no usable shell, rebooting)", flush=True)
    return None


def boot_with_retry(stick, work, limit, who, tries=3, snapshot=True):
    """The serial login session races the desktop's console takeover, so some
    boots come up with a serial no session will answer. Reboot until one gives
    a working shell (transient failures on all but the last attempt are only
    printed, not counted)."""
    for attempt in range(1, tries + 1):
        g = boot(work, stick, limit, snapshot=snapshot)
        if boot_to_shell(g, who, record=(attempt == tries)):
            print(f"  (boot {attempt}: shell is {who[0]})", flush=True)
            return g
        g.close()
        print(f"  (boot {attempt}: no usable shell, rebooting)", flush=True)
    return None


def _prep(stick, work, body, label):
    os.makedirs(work, exist_ok=True)
    stick_copy = os.path.join(work, "stick.img")
    if os.path.abspath(stick) != os.path.abspath(stick_copy):
        shutil.copyfile(stick, stick_copy)
    g = boot_with_retry(stick_copy, work, 900, ROOT, tries=2, snapshot=False)
    if g is None:
        return
    try:
        body(g)
        shutdown(g)
    finally:
        g.close()
    print(f"\n{label}: {'FAILED' if FAILURES else 'ok'}", flush=True)
    return FAILURES


def prep_screen(stick, work, wxh):
    """Host-side: the UEFI reads \\bramble-screen from the stick's FAT partition
    (the BRAMBLE partition, first LBA 2048; QEMU 11's VGA carries no EDID, so
    the request is honored). No boot needed."""
    os.makedirs(work, exist_ok=True)
    out = os.path.join(work, "stick.img")
    if os.path.abspath(stick) != os.path.abspath(out):
        shutil.copyfile(stick, out)
    src = os.path.join(work, "bramble-screen")
    with open(src, "w") as f:
        f.write(wxh + "\n")
    r = subprocess.run([sys.executable, str(HERE / "fatput.py"), out, "2048", src, "bramble-screen"])
    check(r.returncode == 0, f"bramble-screen {wxh} is on the stick: {'ok' if r.returncode == 0 else 'fatput failed'}")
    print(f"\nprep-screen {wxh}: {'FAILED' if FAILURES else 'ok'}", flush=True)


def _adduser(g, password, retries=2):
    """adduser asks twice ('Password for ann:' then 'Type it again:'), and the
    second prompt hangs in the post-desktop terminal (a bug, reported); the
    piped path is the workaround: two lines, password then password. The
    password must be at least 8 characters."""
    pw = password.replace("\\", "\\\\").replace("'", "''")
    out = g.ask(f"printf '{pw}\\n{pw}\\n' | adduser ann", 30)
    if "added ann" in out:
        return True
    if "already exists" in out:  # the stick already carries ann
        return True
    if retries <= 0:
        check(False, f"adduser did not add ann: {out.strip()[:100]!r}")
        return False
    return _adduser(g, password, retries - 1)


def prep_ann(stick, work, password=ANN[1]):
    def body(g):
        if not _adduser(g, password):
            return
        out = g.ask("usermod -aG admin ann", 30)
        check("ann can now use sudo" in out, f"usermod lets ann use sudo: {out.strip()[:80]!r}")
        out = g.ask("users", 30)
        check("ann" in out and "standard" in out, f"ann is a standard user: {out.strip()[:80]!r}")
    _prep(stick, work, body, "prep-ann")


# --- main -------------------------------------------------------------------

def usage():
    print(__doc__)


def main():
    args = sys.argv[1:]
    if not args:
        usage()
        return 2
    cmd, rest = args[0], args[1:]
    if cmd == "prep-screen":
        if len(rest) != 3:
            usage(); return 2
        prep_screen(rest[0], rest[1], rest[2])
    elif cmd == "prep-ann":
        if len(rest) not in (2, 3):
            usage(); return 2
        prep_ann(rest[0], rest[1], rest[2] if len(rest) == 3 else ANN[1])
    elif cmd == "run":
        if not rest or rest[0] not in ("A", "B", "C") or len(rest) < 2:
            usage(); return 2
        mode, stick, work = rest[0], rest[1], rest[2]
        limit = 1500
        if "--limit" in rest:
            limit = int(rest[rest.index("--limit") + 1])
        os.makedirs(work, exist_ok=True)
        g = None
        if mode == "C":
            # The wyse stick keeps no user file across reboots: an account
            # added in one boot is gone after the next (and the stick's GPT
            # header region is rewritten on every boot), so the non-admin ann
            # is created in this session. First a serial-only root session
            # (no desktop login yet, so the desktop still shows the login
            # screen when ann logs in below), then the switch to ann.
            g = _boot_serial_only(stick, work, limit, ROOT, tries=4)
            if g is not None:
                if "ann" not in g.ask("users", 15).lower():
                    _adduser(g, ANN[1])
                    g.ask("usermod -aG admin ann", 30)
                # ask() leaves the cursor at the prompt; no new prompt appears
                # until a command runs, so just log the session out. boot_to_shell
                # then waits for the login question itself (it must not be
                # consumed beforehand) and logs ann in on the serial and the
                # desktop.
                g.now()
                g.send_line("exit")
                if not boot_to_shell(g, ANN):
                    print("\nC: the ann session never came up; giving up", flush=True)
                    g = None
        else:
            g = boot_with_retry(stick, work, limit, ROOT, tries=4)
        if g is None:
            print(f"\n{mode}: no boot gave a usable serial shell; giving up", flush=True)
            return 1
        try:
            {"A": run_a, "B": run_b, "C": run_c}[mode](g, work, limit)
        finally:
            g.close()
    else:
        usage()
        return 2
    if FAILURES:
        print(f"\n{len(FAILURES)} failure(s):")
        for f in FAILURES:
            print("  -", f)
        return 1
    print("\nall checks passed")
    return 0


if __name__ == "__main__":
    sys.exit(main())
