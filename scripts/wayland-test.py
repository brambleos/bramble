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

TIMEOUT = 360
WIDTH, HEIGHT = 1280, 720
NAMES = {"!": "shift-1", " ": "spc", "-": "minus", ".": "dot", "\n": "ret", "/": "slash", "*": "shift-8", "=": "equal", "$": "shift-4", "?": "shift-slash", "_": "shift-minus"}
HELLO = (0x2A, 0x9D, 0x8F)


def pixels(path):
    data = open(path, "rb").read()
    m = re.match(rb"P6\s+(\d+)\s+(\d+)\s+255\s", data)
    w, h = int(m[1]), int(m[2])
    body = data[m.end():]
    return w, h, lambda x, y: tuple(body[(y * w + x) * 3:(y * w + x) * 3 + 3])


def near(a, b, slack=6):
    return all(abs(x - y) <= slack for x, y in zip(a, b))


def main():
    qemu = sys.argv[1:]
    tmp = tempfile.mkdtemp(prefix="bramble-wayland-")
    sock_path = os.path.join(tmp, "monitor")
    cmd = qemu + ["-global", f"bcm2835-fb.xres={WIDTH}", "-global", f"bcm2835-fb.yres={HEIGHT}", "-monitor", f"unix:{sock_path},server,nowait"]
    proc = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    out = b""
    mark = 0
    deadline = time.time() + TIMEOUT
    mon = None
    pos = [WIDTH // 2, HEIGHT // 2]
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

    def expect_all(items, seconds=30):
        nonlocal mark
        start = mark
        end = min(deadline, time.time() + seconds)
        found = {}
        while True:
            for pattern, _ in items:
                if pattern not in found:
                    m = re.search(pattern.encode(), out[start:])
                    if m:
                        found[pattern] = m
            if len(found) == len(items) or time.time() >= end:
                break
            pump(None, 0.1)
        for pattern, why in items:
            if pattern not in found:
                raise AssertionError(f"{why}: did not see {pattern!r}")
        mark = start + max(m.end() for m in found.values())
        return [found[p] for p, _ in items]

    def type_text(text):
        for c in text:
            send(f"sendkey {NAMES.get(c, 'shift-' + c.lower() if c.isupper() else c)}", 0.06)

    def go(x, y, steps=1):
        for i in range(steps):
            tx = pos[0] + (x - pos[0]) // (steps - i)
            ty = pos[1] + (y - pos[1]) // (steps - i)
            send(f"mouse_move {tx - pos[0]} {ty - pos[1]}", 0.3 if i == steps - 1 else 0.12)
            pos[0], pos[1] = tx, ty

    def click():
        send("mouse_button 1", 0.15)
        send("mouse_button 0", 0.5)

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
        login = mark
        m = expect(r"desktop: Terminal opened window \d+ at (-?\d+) (-?\d+) (\d+)x(\d+)", "no Terminal window after login")
        term = [int(v) for v in m.groups()]
        expect("terminal: tab 1 opened", "the Terminal did not open a tab")
        for _ in range(100):
            if b"wayland: listening on /run/user/0/wayland-0" in out[login:]:
                break
            pump(None, 0.1)
        assert b"wayland: listening on /run/user/0/wayland-0" in out[login:], "the Wayland bridge did not start at login"
        pump(None, 1)

        type_text("/Applications/calculator.app\n")
        m = expect(r"desktop: Calculator opened window \d+ at (-?\d+) (-?\d+) (\d+)x(\d+)", "Calculator did not open")
        pump(None, 1.5)
        type_text("7*6=")
        pump(None, 0.8)
        send("sendkey meta_l-c", 0.5)
        send("sendkey meta_l-q", 0.8)
        expect(r"desktop: calculator\.app \(process \d+\) ended", "Calculator did not quit")
        pump(None, 1)

        type_text("/Applications/wlhello.app\n")
        m = expect_all([
            (r"wlhello: connected to /run/user/0/wayland-0", "the client did not see XDG_RUNTIME_DIR and WAYLAND_DISPLAY"),
            (r"wayland: client 1 connected", "the bridge did not accept the client"),
            (r"desktop: Wayland opened window (\d+) at (-?\d+) (-?\d+) (\d+)x(\d+)", "the Wayland toplevel did not become a Bramble window"),
            ("wlhello: decoration server side", "the bridge did not offer server-side decorations"),
            ("wlhello: keymap ok", "libxkbcommon could not read the bridge's keymap"),
            ("wlhello: keyboard focus", "the new window did not get the keyboard"),
        ])[2]
        win, fx, fy, fw, fh = (int(v) for v in m.groups())
        scale = fw / 360
        title_h = fh - round(240 * scale)
        assert 20 <= title_h <= 80, f"the window has no Bramble title bar ({fw}x{fh})"
        pump(None, 1.5)
        _, _, px = shot("wayland-hello")
        body = px(fx + fw // 2, fy + title_h + (fh - title_h) // 2)
        bar = px(fx + fw // 2, fy + title_h // 2)
        assert near(body, HELLO), f"the client's pixels did not reach the window ({body})"
        assert not near(bar, HELLO, 30), f"the window has no Bramble frame above the client ({bar})"

        send("sendkey ctrl-v", 0.8)
        expect(r"wlhello: pasted '42'", "the Bramble clipboard did not reach the Wayland client")

        go(fx + 100, fy + title_h + 50)
        click()
        m = expect_all([(r"wlhello: button 272 pressed at (\d+) (\d+)", "a click did not reach the Wayland client"), (r"wlhello: button 272 released", "the button release did not reach the client")])[0]
        cx, cy = int(m[1]), int(m[2])
        assert abs(cx - round(100 / scale)) <= 3 and abs(cy - round(50 / scale)) <= 3, f"the click landed at {cx},{cy}"
        type_text("Hi there!\n")
        expect(r"wlhello: typed Hi there!", "typing did not reach the Wayland client")
        _, _, px = shot("wayland-typed")
        mark_px = px(fx + 100 - 4, fy + title_h + 50 - 4)
        assert near(mark_px, (0xE7, 0x6F, 0x51), 10), f"the client did not redraw after the click ({mark_px})"

        go(fx + fw - 2, fy + fh - 2)
        send("mouse_button 1", 0.3)
        go(fx + fw + 120, fy + fh + 80, steps=4)
        send("mouse_button 0", 0.8)
        expect(r"wlhello: configure (\d+)x(\d+)", "resizing the window did not configure the client")
        fw2, fh2 = fw + 120, fh + 80
        last = re.findall(rb"wlhello: configure (\d+)x(\d+)", out)[-1]
        want = (round(fw2 / scale), round((fh2 - title_h) / scale))
        assert abs(int(last[0]) - want[0]) <= 2 and abs(int(last[1]) - want[1]) <= 2, f"the client was last told {last}, not {want}"
        for _ in range(10):
            pump(None, 1)
            _, _, px = shot("wayland-resized")
            corner = px(fx + fw2 - 20, fy + fh2 - 20)
            if near(corner, HELLO):
                break
        assert near(corner, HELLO), f"the client did not fill the resized window ({corner})"

        send("sendkey ctrl-c", 0.8)
        expect_all([("wlhello: copied", "Ctrl-C did not reach the client"), (r"wayland: client 1 copied 15 bytes to the clipboard", "the client's selection did not reach the Bramble clipboard")])

        go(fx + 14, fy + 15)
        click()
        pump(None, 0.5)
        if b"wlhello: asking before closing" not in out[mark:]:
            click()
        expect(r"wlhello: asking before closing", "the close button did not reach the Wayland client")
        pump(r"stopping it|is hidden|wayland: client 1 closed window", 12)
        late = re.search(rb"[^\r\n]*(?:stopping it|is hidden|wayland: client 1 closed window)[^\r\n]*", out[mark:])
        assert not late, "a client that asks before closing lost its window: " + late[0].decode(errors="replace")
        click()
        expect_all([("wlhello: closing", "the close button did not reach the Wayland client"), ("wlhello: bye", "the Wayland client did not end cleanly"), (r"wayland: client 1 disconnected", "the bridge did not notice the client leaving")])

        go(term[0] + term[2] // 4, term[1] + term[3] - 30)
        click()
        pump(None, 1)
        for attempt in range(2):
            at = len(out)
            type_text("echo got ")
            send("sendkey meta_l-v", 0.4)
            type_text("\n")
            if attempt or pump(r"(?m)^got wayland says hi", 20) or b"echo" in out[at:]:
                break
            print("\nwayland-test: nothing typed reached the Terminal within 20 s; clicking it and typing the line again")
            if shots:
                shot("typing-lost")
            click()
            pump(None, 1)
        expect(r"(?m)^got wayland says hi", "the Wayland selection could not be pasted in the Terminal")

        type_text("/Applications/testdraw2.app\n")
        m = expect_all([(r"wayland: client 2 connected", "SDL did not connect to the bridge"), (r"desktop: Wayland opened window (\d+) at (-?\d+) (-?\d+) (\d+)x(\d+)", "SDL did not open a window through the bridge")])[1]
        sw, sx, sy, sww, swh = (int(v) for v in m.groups())
        drawn = False
        for _ in range(15):
            pump(None, 2)
            _, _, px = shot("wayland-sdl")
            grey = white = total = 0
            for yy in range(sy + title_h + 4, sy + swh - 4, 6):
                for xx in range(sx + 4, sx + sww - 4, 6):
                    p = px(xx, yy)
                    total += 1
                    grey += near(p, (0xA0, 0xA0, 0xA0), 4)
                    white += p == (255, 255, 255)
            if grey > total // 3 and white > total // 100:
                drawn = True
                break
        assert drawn, f"SDL's testdraw2 did not draw in its window ({grey} grey and {white} white of {total})"
        send("sendkey meta_l-w", 1)
        expect(r"wayland: client 2 disconnected", "SDL did not quit when its window was closed", 90)
        pump(None, 1)
        assert b"did not close its window" not in out, "a window was force closed"
        assert not re.search(rb"wayland\.app \(process \d+\) ended", out), "the Wayland bridge stopped"
        bad = re.findall(rb"gpu: sim (?:mismatch|cannot show)[^\r\n]*", out)
        assert not bad, "the simulated display engine differs from the CPU compositor: " + bad[0].decode(errors="replace")
        print("\nPASS: the Wayland bridge starts at login on $XDG_RUNTIME_DIR/wayland-0; a wl_shm client gets a Bramble window with Bramble's frame (server-side decorations), an xkb keymap, clicks, typing and resizing; the clipboard goes both ways; SDL2 draws through its Wayland backend; closing windows ends the clients cleanly")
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
