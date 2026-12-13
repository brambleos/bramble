#!/usr/bin/env python3
import os
import re
import select
import socket
import subprocess
import sys
import tempfile
import time

TIMEOUT = 420
WIDTH, HEIGHT = 1280, 720
NAMES = {" ": "spc", "-": "minus", ".": "dot", "\n": "ret", "/": "slash"}
PROBE = "/Applications/clatency.app"
RESULT = r"clatency: {}: (\d+) calls in ([\d.]+) s, median (\d+) us, 99th (\d+) us, 99.9th (\d+) us, worst (\d+) us, (\d+) over 2 ms \((\d+) ms in all\)"
SUMMARY = r"display engine sim: (\d+) frames watched, (\d+) with 4 or more planes, (\d+) plane checks, (\d+) changes on screen"


def main():
    qemu = sys.argv[1:]
    tmp = tempfile.mkdtemp(prefix="bramble-flicker-")
    sock_path = os.path.join(tmp, "monitor")
    cmd = qemu + ["-global", f"bcm2835-fb.xres={WIDTH}", "-global", f"bcm2835-fb.yres={HEIGHT}", "-monitor", f"unix:{sock_path},server,nowait"]
    proc = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    out = b""
    mark = 0
    deadline = time.time() + TIMEOUT
    mon = None
    pos = [0, 0]

    def pump(until, seconds):
        nonlocal out
        end = min(deadline, time.time() + seconds)
        while time.time() < end:
            if until is not None and re.search(until.encode(), out[mark:]):
                return True
            r, _, _ = select.select([proc.stdout], [], [], 0.02)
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
            send(f"sendkey {NAMES.get(c, 'shift-' + c.lower() if c.isupper() else c)}", 0.05)

    def go(x, y, wait=0.15):
        x, y = min(max(x, 0), WIDTH - 1), min(max(y, 0), HEIGHT - 1)
        send(f"mouse_move {x - pos[0]} {y - pos[1]}", wait)
        pos[0], pos[1] = x, y

    def sweep(x, y, steps, wait=0.02):
        x0, y0 = pos
        for i in range(1, steps + 1):
            go(x0 + (x - x0) * i // steps, y0 + (y - y0) * i // steps, wait)

    def click(wait=0.5):
        send("mouse_button 1", 0.12)
        send("mouse_button 0", wait)

    def wiggle(cx, cy, span, seconds):
        end = time.time() + seconds
        k = 0
        while time.time() < end:
            sweep(cx + (span if k % 2 == 0 else -span), cy + (k % 3 - 1) * span // 3, 6)
            k += 1

    def window(name):
        m = expect(rf"desktop: {name} opened window (\d+) at (-?\d+) (-?\d+) (\d+)x(\d+)", f"{name} did not open a window")
        return [int(v) for v in m.groups()]

    def probe(label):
        m = expect(RESULT.format(label), f"the {label} latency probe did not finish", 90)
        return [float(v) for v in m.groups()]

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
        _, tx, ty, tw, th = window("Terminal")
        expect("terminal: tab 1 opened", "no Terminal tab after login")
        pump(None, 1.5)
        type_text(f"{PROBE} 4 idle\n")
        idle = probe("idle")
        pump(None, 0.5)
        send("mouse_move -3000 -3000", 0.3)
        pos[0], pos[1] = 0, 0
        dock = [int(v) for v in re.findall(rb"desktop: dock at ([\d ]+)", out)[-1].split()]
        files_x, term_x, cal_x, dock_y = dock[0], dock[2], dock[3], dock[-1]

        type_text(f"{PROBE} 45 busy\n")
        pump(None, 0.5)
        sweep(tx + tw // 2, ty + th // 2, 20)
        sweep(WIDTH - 40, 12, 25)
        sweep(files_x, dock_y, 25)
        wiggle(files_x + 120, dock_y, 140, 2.0)

        go(tx + 53, ty + 14)
        click(0.15)
        sweep(WIDTH // 2, HEIGHT // 2, 25, 0.015)
        expect("desktop: Zoom animation for window", "the green button did not zoom the Terminal")
        pump(None, 0.6)
        send("sendkey meta_l-m", 0.02)
        sweep(term_x, dock_y - 30, 30, 0.015)
        expect("desktop: Minimize animation for window", "Cmd+M did not minimise the zoomed Terminal")
        pump(None, 0.5)
        sweep(term_x, dock_y, 4)
        click(0.15)
        sweep(WIDTH // 2, HEIGHT // 3, 30, 0.015)
        expect("desktop: Restore animation for window", "clicking the Dock did not restore the zoomed Terminal")
        pump(None, 0.6)
        go(WIDTH // 2, 40)
        for _ in range(2):
            send("mouse_button 1", 0.06)
            send("mouse_button 0", 0.06)
        sweep(WIDTH // 3, HEIGHT // 2, 25, 0.015)
        expect("desktop: Zoom animation for window", "double-clicking the title bar did not zoom the Terminal back")
        pump(None, 0.6)

        go(tx + tw // 2, ty + 10)
        send("mouse_button 1", 0.15)
        for i in range(30):
            go(pos[0] + (9 if i < 15 else -7), pos[1] + (5 if i % 4 < 2 else -3), 0.04)
        send("mouse_button 0", 0.4)
        sweep(cal_x, dock_y, 20)
        click(1.0)
        _, cx, cy, cw, chh = window("Calendar")
        expect("calendar: settings button", "the Calendar app did not draw")
        pump(None, 0.8)
        for _ in range(2):
            send("sendkey meta_l-m", 0.02)
            sweep(cal_x, dock_y - 40, 30, 0.015)
            expect("desktop: Minimize animation for window", "Cmd+M did not animate the Calendar into the Dock")
            pump(None, 0.5)
            sweep(cal_x, dock_y, 4)
            click(0.15)
            sweep(cx + cw // 2, cy + chh // 2, 30, 0.015)
            expect("desktop: Restore animation for window", "clicking the Dock did not restore the Calendar")
            pump(None, 0.6)
        sweep(files_x, dock_y, 25)
        wiggle(files_x + 120, dock_y, 140, 2.0)
        busy = probe("busy")

        send("sendkey meta_l-shift-q", 0.6)
        send("sendkey ret", 0.6)
        expect("desktop: root logged out", "log out did not finish")
        m = expect(SUMMARY, "the stats did not report the simulated display engine", 20)
        watched, crowded, checks, changes = (int(v) for v in m.groups())
        pump(None, 1)
        flicker = re.findall(rb"gpu: sim flicker[^\r\n]*", out)
        mismatch = re.findall(rb"gpu: sim (?:mismatch|cannot show)[^\r\n]*", out)
        print(f"\nidle probe: {idle[0]:.0f} calls, median {idle[2]:.0f} us, 99th {idle[3]:.0f} us, worst {idle[5]:.0f} us, {idle[6]:.0f} over 2 ms ({idle[7]:.0f} ms)")
        print(f"busy probe: {busy[0]:.0f} calls, median {busy[2]:.0f} us, 99th {busy[3]:.0f} us, 99.9th {busy[4]:.0f} us, worst {busy[5]:.0f} us, {busy[6]:.0f} over 2 ms ({busy[7]:.0f} ms)")
        print(f"display engine: {watched} frames watched, {crowded} with 4 or more planes, {checks} plane checks, {changes} changes on screen")
        assert b"panic" not in out.lower(), "the kernel panicked"
        assert not flicker, f"{len(flicker)} reports of memory changing on screen; first: " + flicker[0].decode(errors="replace")
        assert changes == 0, f"{changes} changes on screen"
        assert crowded >= 20, f"only {crowded} frames had an animation, a drag or a magnified Dock on screen"
        assert not mismatch, "the simulated display engine differs from the CPU compositor: " + mismatch[0].decode(errors="replace")
        print("PASS: no display list word or plane image changed while the simulated display engine showed it, through cursor sweeps, Dock magnification, a window drag, minimise, restore and zoom animations")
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
