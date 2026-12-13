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

TIMEOUT = 900
WIDTH, HEIGHT = 1280, 720
NAMES = {" ": "spc", "-": "minus", ".": "dot", "\n": "ret", "/": "slash", "=": "equal", "_": "shift-minus"}
DEBIAN = "/usr/compat/debian/usr/bin"
COMMAND = f"GDK_BACKEND=wayland NO_AT_BRIDGE=1 GSETTINGS_BACKEND=memory {DEBIAN}/gtk3-demo\n"


def pixels(path):
    data = open(path, "rb").read()
    m = re.match(rb"P6\s+(\d+)\s+(\d+)\s+255\s", data)
    w, h = int(m[1]), int(m[2])
    body = data[m.end():]
    return w, h, lambda x, y: tuple(body[(y * w + x) * 3:(y * w + x) * 3 + 3])


def main():
    qemu = sys.argv[1:]
    tmp = tempfile.mkdtemp(prefix="bramble-glibc-gui-")
    sock_path = os.path.join(tmp, "monitor")
    cmd = qemu + ["-global", f"bcm2835-fb.xres={WIDTH}", "-global", f"bcm2835-fb.yres={HEIGHT}", "-monitor", f"unix:{sock_path},server,nowait"]
    proc = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    out = b""
    mark = 0
    deadline = time.time() + TIMEOUT
    mon = None
    shots = os.environ.get("BRAMBLE_SHOTS")

    def pump(until, seconds):
        nonlocal out
        end = min(deadline, time.time() + seconds)
        while time.time() < end:
            if until is not None and re.search(until.encode(), out[mark:]):
                return True
            r, _, _ = select.select([proc.stdout], [], [], 0.05)
            if r:
                chunk = os.read(proc.stdout.fileno(), 65536)
                if not chunk:
                    return False
                out += chunk
                sys.stdout.write(chunk.decode(errors="replace"))
                sys.stdout.flush()
        return until is None or re.search(until.encode(), out[mark:]) is not None

    def send(line, wait=0.1):
        mon.sendall(line.encode() + b"\n")
        pump(None, wait)

    def expect(pattern, why, seconds=30):
        nonlocal mark
        if not pump(pattern, seconds):
            raise AssertionError(f"{why}: did not see {pattern!r}")
        m = re.search(pattern.encode(), out[mark:])
        mark += m.end()
        return m

    def type_text(text):
        for c in text:
            send(f"sendkey {NAMES.get(c, 'shift-' + c.lower() if c.isupper() else c)}", 0.06)

    def shot(name):
        path = os.path.join(tmp, name + ".ppm")
        for _ in range(3):
            send(f"screendump {path}", 0.5)
            for _ in range(150):
                if os.path.exists(path) and os.path.getsize(path) >= WIDTH * HEIGHT * 3:
                    break
                pump(None, 0.1)
            if os.path.exists(path):
                break
        if not os.path.exists(path):
            raise AssertionError(f"no screenshot for {name}")
        if shots:
            os.makedirs(shots, exist_ok=True)
            shutil.copy(path, shots)
            if shutil.which("sips"):
                subprocess.run(["sips", "-s", "format", "png", path, "--out", os.path.join(shots, name + ".png")], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        return pixels(path)

    def drawn(px, x, y, w, h):
        light = dark = total = 0
        colours = set()
        for yy in range(y + 4, y + h - 4, 4):
            for xx in range(x + 4, x + w - 4, 4):
                p = px(xx, yy)
                total += 1
                lum = (p[0] * 3 + p[1] * 6 + p[2]) // 10
                light += lum > 200
                dark += lum < 90
                colours.add((p[0] >> 3, p[1] >> 3, p[2] >> 3))
        return light, dark, total, len(colours)

    try:
        expect("desktop: ", "the desktop did not start", 120)
        for _ in range(50):
            try:
                mon = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
                mon.connect(sock_path)
                break
            except OSError:
                time.sleep(0.1)
        pump(None, 1.5)
        type_text("root\n")
        expect("desktop: root logged in", "login failed")
        login = mark
        expect(r"desktop: Terminal opened window \d+ at (-?\d+) (-?\d+) (\d+)x(\d+)", "no Terminal window after login")
        expect("terminal: tab 1 opened", "the Terminal did not open a tab")
        for _ in range(100):
            if b"wayland: listening on /run/user/0/wayland-0" in out[login:]:
                break
            pump(None, 0.1)
        assert b"wayland: listening on /run/user/0/wayland-0" in out[login:], "the Wayland bridge did not start at login"
        pump(None, 1)
        began = time.time()
        type_text(COMMAND)
        expect(r"wayland: client \d+ connected", "gtk3-demo did not connect to the Wayland bridge", 300)
        m = expect(r"desktop: Wayland opened window (\d+) at (-?\d+) (-?\d+) (\d+)x(\d+)", "gtk3-demo did not open a window through the bridge", 300)
        win, fx, fy, fw, fh = (int(v) for v in m.groups())
        print(f"\nglibc-gui: gtk3-demo opened a {fw}x{fh} window {time.time() - began:.0f} s after the command")
        ok = None
        for _ in range(30):
            pump(None, 3)
            _, _, px = shot("gtk3-demo")
            light, dark, total, colours = drawn(px, fx, fy + 40, fw, fh - 40)
            if light > total // 2 and dark > total // 200 and colours >= 12:
                ok = (light, dark, total, colours)
                break
        assert ok, f"gtk3-demo did not draw its window ({light} light, {dark} dark of {total}, {colours} colours)"
        print(f"glibc-gui: the window has {ok[0]} light and {ok[1]} dark samples of {ok[2]}, {ok[3]} colours")
        send("sendkey meta_l-w", 1)
        expect(r"wayland: client \d+ disconnected", "gtk3-demo did not quit when its window was closed", 120)
        pump(None, 1)
        assert not re.search(rb"wayland\.app \(process \d+\) ended", out), "the Wayland bridge stopped"
        said = sorted(set(re.findall(rb"unknown system call \d+", out)))
        for s in said:
            print("    kernel said: " + s.decode())
        print("\nPASS: Debian's GTK 3 gtk3-demo (glibc) runs from the Terminal, opens a window on the desktop through the Wayland bridge, draws its widgets and quits when the window is closed")
    except AssertionError as e:
        print(f"\nFAIL: {e}")
        if shots:
            try:
                shot("failure")
            except Exception:
                pass
        sys.exit(1)
    finally:
        proc.kill()
        shutil.rmtree(tmp, ignore_errors=True)


if __name__ == "__main__":
    main()
