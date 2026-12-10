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

TIMEOUT = 300
WIDTH, HEIGHT = 1280, 720
NAMES = {" ": "spc", "-": "minus", ".": "dot", "\n": "ret", "/": "slash"}


def pixels(path):
    data = open(path, "rb").read()
    m = re.match(rb"P6\s+(\d+)\s+(\d+)\s+255\s", data)
    w, h = int(m[1]), int(m[2])
    body = data[m.end():]
    return w, h, lambda x, y: tuple(body[(y * w + x) * 3:(y * w + x) * 3 + 3])


def main():
    out_dir, qemu = os.path.abspath(sys.argv[1]), sys.argv[2:]
    os.makedirs(out_dir, exist_ok=True)
    tmp = tempfile.mkdtemp(prefix="bramble-vkcube-")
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
        path = os.path.join(out_dir, name + ".ppm")
        if os.path.exists(path):
            os.remove(path)
        send(f"screendump {path}", 0.5)
        for _ in range(150):
            if os.path.exists(path) and os.path.getsize(path) >= WIDTH * HEIGHT * 3:
                break
            pump(None, 0.1)
        if not os.path.exists(path):
            raise AssertionError(f"no screenshot for {name}")
        if shutil.which("sips"):
            subprocess.run(["sips", "-s", "format", "png", path, "--out", path[:-4] + ".png"], capture_output=True)
        return pixels(path)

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
        expect("desktop: root logged in", "login failed")
        expect("terminal: tab 1 opened", "no Terminal window after login")
        pump(None, 1)
        type_text("/Applications/vkcube.app\n")
        m = expect(r"Vulkan Cube opened window (\d+) at (-?\d+) (-?\d+) (\d+)x(\d+)", "vkcube did not open a window", 60)
        _, x, y, w, h = [int(v) for v in m.groups()]
        pump(None, 15)
        _, _, first = shot("vkcube-1")
        pump(None, 8)
        width, height, at = shot("vkcube-2")
        points = [(px, py) for px in range(max(x, 0), min(x + w, width), 4) for py in range(max(y, 0), min(y + h, height), 4)]
        colours = {at(px, py) for px, py in points}
        grey = sum(1 for px, py in points if all(abs(v - 51) <= 6 for v in at(px, py)))
        teal = sum(1 for c in colours if c[2] > c[0] + 40 and c[1] > c[0] + 20)
        moved = sum(1 for px, py in points if at(px, py) != first(px, py))
        print(f"\nvkcube window {w}x{h} at {x},{y}: {len(colours)} colours, {grey} of {len(points)} points clear grey, "
              f"{teal} blue-green shades, {moved} points changed between shots")
        if grey < len(points) // 10:
            raise AssertionError("the vkcube window does not show the grey clear colour")
        if len(colours) < 40 or teal < 3:
            raise AssertionError("the vkcube window does not show the textured cube")
        if moved < len(points) // 100:
            raise AssertionError("the cube did not turn between the two shots")
        print(f"PASS: shots in {out_dir}")
        return 0
    except AssertionError as e:
        print(f"\nFAIL: {e}")
        return 1
    finally:
        if mon:
            mon.close()
        if proc.poll() is None:
            proc.kill()
            proc.wait()


if __name__ == "__main__":
    sys.exit(main())
