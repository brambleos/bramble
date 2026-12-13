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

TIMEOUT = 1500
WIDTH, HEIGHT = 1280, 720
NAMES = {"/": "slash", ">": "shift-dot", " ": "spc", "-": "minus", ".": "dot", "\n": "ret", "|": "shift-backslash", ";": "semicolon"}
BLOCK = 8 << 20
ALPHA = 15
BRAVO = 5


def keys(text):
    return [NAMES.get(c, f"shift-{c.lower()}" if c.isupper() else c) for c in text]


def main():
    qemu = sys.argv[1:]
    speed_only = os.environ.get("FILES_COPY_SPEED_ONLY") == "1"
    tmp = tempfile.mkdtemp(prefix="bramble-files-copy-")
    sock_path = os.path.join(tmp, "monitor")
    cmd = qemu + ["-global", f"bcm2835-fb.xres={WIDTH}", "-global", f"bcm2835-fb.yres={HEIGHT}", "-monitor", f"unix:{sock_path},server,nowait"]
    proc = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    out = b""
    mark = 0
    deadline = time.time() + TIMEOUT
    mon = None
    seen = {}

    def pump(until, seconds):
        nonlocal out
        end = min(deadline, time.time() + seconds)
        while time.time() < end:
            if until is not None and until.encode() in out[mark:]:
                return True
            r, _, _ = select.select([proc.stdout], [], [], 0.02)
            if r:
                chunk = os.read(proc.stdout.fileno(), 65536)
                if not chunk:
                    return False
                now = time.time()
                start = max(0, len(out) - 64)
                out += chunk
                for key in (b"files: copying 1 item(s)", b"files: copying done"):
                    if key not in seen and key in out[start:]:
                        seen[key] = now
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

    def expect_re(pattern, why, seconds=30):
        nonlocal mark
        end = time.time() + seconds
        while True:
            m = re.search(pattern.encode(), out[mark:])
            if m:
                mark += m.end()
                return m
            if time.time() > end:
                raise AssertionError(f"{why}: did not see {pattern!r}")
            pump(None, 0.1)

    def frame(window, seconds=10):
        end = time.time() + seconds
        while True:
            m = re.findall(rb"desktop: Files opened window " + window.encode() + rb" at (-?\d+) (-?\d+) (\d+)x(\d+)", out)
            if m:
                return int(m[-1][0]), int(m[-1][1])
            if time.time() > end:
                raise AssertionError(f"window {window} has no frame")
            pump(None, 0.1)

    def type_text(text):
        for k in keys(text):
            send(f"sendkey {k}", 0.04)

    def run(line, done="ok"):
        type_text(f"{line}; echo {done}\n")
        expect(f"\n{done}", f"the terminal did not run {line!r}", 120)

    def shot(name):
        path = os.path.join(tmp, name + ".ppm")
        send(f"screendump {path}", 0.4)
        for _ in range(60):
            if os.path.exists(path) and os.path.getsize(path) >= WIDTH * HEIGHT * 3:
                break
            pump(None, 0.05)
        if os.environ.get("BRAMBLE_SHOTS"):
            shutil.copy(path, os.environ["BRAMBLE_SHOTS"])
        return path

    pos = [0, 0]

    def go(x, y):
        send(f"mouse_move {x - pos[0]} {y - pos[1]}", 0.3)
        pos[0], pos[1] = x, y

    def click():
        send("mouse_button 1", 0.12)
        send("mouse_button 0", 0.3)

    def two_rows(bx, by):
        type_text("alpha")
        send("sendkey meta_l-c", 0.2)
        send("sendkey meta_l-v", 0.1)
        expect("files: copying 1 item(s)", "Cmd+V did not start the first copy")
        expect_re(r"files: copy window \d+ shows 1 rows", "the Copy window did not open for a long copy", 10)
        go(bx + 220, by + 12)
        click()
        type_text("bravo")
        send("sendkey meta_l-c", 0.2)
        send("sendkey meta_l-v", 0.1)
        expect("files: copying 1 item(s)", "a second copy did not start while the first ran")
        m = expect_re(r"files: copy window (\d+) shows 2 rows\r?\n", "the Copy window did not show two rows", 10)
        wx, wy = frame(m[1].decode())
        pump(None, 0.4)
        shot("files-copy-two-rows")
        rows = re.findall(rb"files: copy row (\d+) (.+?) stop at (\d+) (\d+)\r?\n", out)
        first = rows[-2]
        assert first[0] == b"1", f"the Copy window rows are {rows[-2:]}"
        sx, sy = int(first[2]), int(first[3])
        go(wx + sx, wy + sy)
        click()
        expect_re(r"files: copying stopped, removed the unfinished /root/alpha copy[^\n]*/big\.bin", "the stop button did not cancel the copy cleanly", 10)
        expect("files: copying done", "the other copy did not finish", 120)
        expect("files: copy window closed", "the Copy window did not close after the last copy")
        print("\nPASS: two copies at once, Copy window with two rows, stop button, window closes")
        return 0

    try:
        expect("desktop: ", "the desktop did not start", 90)
        for _ in range(50):
            try:
                mon = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
                mon.connect(sock_path)
                break
            except OSError:
                time.sleep(0.1)
        pump(None, 2.5)
        type_text("root\n")
        expect("desktop: root logged in", "login with the default password failed")
        expect("terminal: tab 1 opened", "no Terminal tab after login")
        pump(None, 1.5)
        run("mkdir alpha bravo")
        if not speed_only:
            run("touch /tmp/.files-slow-copy")
        run(f"yes 0123456789abcde | head -c {BLOCK} > m")
        for _ in range(ALPHA):
            run("cat m >> alpha/big.bin")
        for k in range(BRAVO):
            run(f"cp m bravo/{k}")
        run("rm m; ls -l alpha", "made")
        assert f" {ALPHA * BLOCK} ".encode() in out, "alpha/big.bin has the wrong size"
        dock = [int(v) for v in re.findall(rb"desktop: dock at ([\d ]+)", out)[-1].split()]
        files_x, dock_y = dock[0], dock[-1]
        send("mouse_move -3000 -3000", 0.3)
        go(files_x, dock_y)
        click()
        m = expect_re(r"files: window (\d+) opened at /root\r?\n", "clicking the dock did not open Files")
        bx, by = frame(m[1].decode())
        pump(None, 1.5)
        if not speed_only:
            return two_rows(bx, by)
        type_text("alpha")
        send("sendkey meta_l-c", 0.3)
        send("sendkey meta_l-v", 0.1)
        expect("files: copying 1 item(s)", "Cmd+V did not start copying alpha")
        expect("files: copying done", "copying alpha did not finish", 1200)
        secs = seen[b"files: copying done"] - seen[b"files: copying 1 item(s)"]
        mib = ALPHA * BLOCK >> 20
        print(f"\nCOPY SPEED: {mib} MiB in {secs:.2f} s = {mib / secs:.1f} MiB/s", flush=True)
        print("\nPASS: copy speed measured")
        return 0

    except AssertionError as e:
        print(f"\nFAIL: {e}")
        return 1
    finally:
        proc.kill()
        proc.wait()
        shutil.rmtree(tmp, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
