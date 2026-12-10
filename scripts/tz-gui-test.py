#!/usr/bin/env python3
import os
import re
import select
import shutil
import socket
import subprocess
import sys
import tempfile
import time

TIMEOUT = 240
WIDTH, HEIGHT = 1280, 720
NAMES = {"/": "slash", " ": "spc", "-": "minus", ".": "dot", "\n": "ret", "+": "shift-equal", "%": "shift-5"}


def keys(text):
    return [NAMES.get(c, f"shift-{c.lower()}" if c.isupper() else c) for c in text]


def main():
    qemu = sys.argv[1:]
    tmp = tempfile.mkdtemp(prefix="bramble-tz-gui-")
    sock_path = os.path.join(tmp, "monitor")
    cmd = qemu + ["-global", f"bcm2835-fb.xres={WIDTH}", "-global", f"bcm2835-fb.yres={HEIGHT}", "-monitor", f"unix:{sock_path},server,nowait"]
    proc = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    out = b""
    mark = 0
    deadline = time.time() + TIMEOUT
    mon = None

    def pump(until, seconds):
        nonlocal out
        end = min(deadline, time.time() + seconds)
        while time.time() < end:
            if until is not None and until.encode() in out[mark:]:
                return True
            r, _, _ = select.select([proc.stdout], [], [], 0.05)
            if r:
                chunk = os.read(proc.stdout.fileno(), 65536)
                if not chunk:
                    return False
                out += chunk
                sys.stdout.write(chunk.decode(errors="replace"))
                sys.stdout.flush()
        return until is None or until.encode() in out[mark:]

    def send(line, wait=0.1):
        mon.sendall(line.encode() + b"\n")
        pump(None, wait)

    def expect(text, why, seconds=30):
        nonlocal mark
        if not pump(text, seconds):
            raise AssertionError(f"{why}: did not see {text!r}")
        mark = out.index(text.encode(), mark) + len(text)

    def both(texts, why, seconds=10):
        nonlocal mark
        start = mark
        end = time.time() + seconds
        while not all(re.search(t.encode(), out[start:]) for t in texts):
            if time.time() > end:
                missing = [t for t in texts if not re.search(t.encode(), out[start:])]
                raise AssertionError(f"{why}: did not see {missing!r}")
            pump(None, 0.2)
        mark = max(start + re.search(t.encode(), out[start:]).end() for t in texts)

    def type_text(text):
        for k in keys(text):
            send(f"sendkey {k}", 0.05)

    def shot(name):
        path = os.path.join(tmp, name + ".ppm")
        send(f"screendump {path}", 0.5)
        for _ in range(60):
            if os.path.exists(path) and os.path.getsize(path) >= WIDTH * HEIGHT * 3:
                break
            pump(None, 0.1)
        if os.environ.get("BRAMBLE_SHOTS"):
            shutil.copy(path, os.environ["BRAMBLE_SHOTS"])
        data = open(path, "rb").read()
        m = re.match(rb"P6\s+(\d+)\s+(\d+)\s+255\s", data)
        return data[m.end():]

    try:
        expect("desktop: ", "the desktop did not start", 90)
        for _ in range(50):
            try:
                mon = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
                mon.connect(sock_path)
                break
            except OSError:
                time.sleep(0.1)
        pump(None, 1.5)
        type_text("root\n")
        expect("desktop: root logged in", "login with the default password failed")
        expect("terminal: tab 1 opened", "no Terminal tab after login")
        pump(None, 1.0)
        if not re.search(rb"desktop: menu bar clock \S.* UTC", out):
            raise AssertionError("the menu bar clock was not drawn in UTC before a zone was chosen")
        type_text("/System/Applications/settings.app time\n")
        expect("settings: pane Date & Time", "System Settings did not open at Date & Time")
        pump(None, 1.0)
        type_text("kathm")
        expect('settings: zone search "kathm" finds 1 first Asia/Kathmandu', "searching for kathm did not find Kathmandu")
        pump(None, 0.8)
        px = shot("tz-picker")
        if sum(px[(HEIGHT // 2 * WIDTH + WIDTH // 2) * 3:][:3]) < 60:
            raise AssertionError("the picker screen is black")
        send("sendkey ret", 0.5)
        expect("tz: time zone Asia/Kathmandu", "Enter in the picker did not set the zone")
        both([r"settings: time zone Asia/Kathmandu", r"desktop: menu bar clock [^\r\n]* \+0545"], "Settings and the menu bar clock did not follow Kathmandu")
        send("sendkey esc", 0.3)
        type_text("poland")
        expect('settings: zone search "poland" finds 1 first Europe/Warsaw', "searching for a country did not find its zone")
        send("sendkey ret", 0.5)
        expect("tz: time zone Europe/Warsaw", "the second pick did not set the zone")
        both([r"settings: time zone Europe/Warsaw", r"desktop: menu bar clock [^\r\n]* CET"], "Settings and the menu bar clock did not follow Warsaw")
        send("sendkey esc", 0.3)
        type_text("utc+5")
        expect('settings: zone search "utc+5" finds ', "searching for a fixed offset did not run")
        if not re.search(rb'settings: zone search "utc\+5" finds \d+ first Etc/GMT-5', out):
            raise AssertionError("utc+5 did not find the UTC+05:00 fixed offset first")
        pump(None, 0.5)
        shot("tz-picker-offset")
        send("sendkey meta_l-q", 1.0)
        type_text("systemsetup -gettimezone\n")
        expect("Time Zone: Europe/Warsaw", "the shell did not see the zone picked in Settings")
        type_text("date +%Z\n")
        expect("\r\nCET\r\n", "date in an open Terminal did not follow the zone picked in Settings")
        print("\nPASS: tz gui: the Date & Time picker found Kathmandu by city, Warsaw by country and UTC+05:00 by offset, set the zone the shell sees, and the menu bar clock followed")
    finally:
        proc.kill()
        proc.wait()
        shutil.rmtree(tmp, ignore_errors=True)


if __name__ == "__main__":
    main()
