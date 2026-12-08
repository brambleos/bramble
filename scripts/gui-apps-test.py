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
NAMES = {"!": "shift-1", " ": "spc", "-": "minus", ".": "dot", "\n": "ret", "/": "slash", "*": "shift-8", "=": "equal", "+": "shift-equal", ";": "semicolon", "\\": "backslash"}


def pixels(path):
    data = open(path, "rb").read()
    m = re.match(rb"P6\s+(\d+)\s+(\d+)\s+255\s", data)
    w, h = int(m[1]), int(m[2])
    body = data[m.end():]
    return w, h, lambda x, y: tuple(body[(y * w + x) * 3:(y * w + x) * 3 + 3])


def main():
    qemu = sys.argv[1:]
    tmp = tempfile.mkdtemp(prefix="bramble-apps-")
    sock_path = os.path.join(tmp, "monitor")
    cmd = qemu + ["-global", f"bcm2835-fb.xres={WIDTH}", "-global", f"bcm2835-fb.yres={HEIGHT}", "-monitor", f"unix:{sock_path},server,nowait"]
    proc = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    out = b""
    mark = 0
    deadline = time.time() + TIMEOUT
    mon = None
    pos = [WIDTH // 2, HEIGHT // 2]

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

    def go(x, y):
        send(f"mouse_move {x - pos[0]} {y - pos[1]}", 0.3)
        pos[0], pos[1] = x, y

    def click():
        send("mouse_button 1", 0.15)
        send("mouse_button 0", 0.5)

    def shot(name):
        path = os.path.join(tmp, name + ".ppm")
        send(f"screendump {path}", 0.5)
        for _ in range(40):
            if os.path.exists(path) and os.path.getsize(path) >= WIDTH * HEIGHT * 3:
                break
            pump(None, 0.1)
        if os.environ.get("BRAMBLE_SHOTS"):
            shutil.copy(path, os.environ["BRAMBLE_SHOTS"])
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
        expect("desktop: terminal 1 opened", "no terminal window after login")
        pump(None, 1)
        type_text("/Applications/calculator.app\n")
        m = expect(r"desktop: Calculator opened window (\d+) at (-?\d+) (-?\d+) (\d+)x(\d+)", "Calculator did not open a window")
        win, fx, fy, fw, fh = (int(v) for v in m.groups())
        scale = fw / 232
        title_h = fh - round(340 * scale)
        pump(None, 1.5)
        _, _, px = shot("calculator")
        inside = px(fx + fw // 2, fy + title_h + fh // 2)
        assert inside != (255, 255, 255) and sum(inside) < 600, f"the Calculator window was not drawn ({inside})"
        go(fx + fw // 2, fy + title_h // 2)
        send("mouse_button 1", 0.3)
        shift = WIDTH - 40 - fw - fx
        for _ in range(4):
            go(pos[0] + shift // 4, pos[1])
        send("mouse_button 0", 0.6)
        fx += (shift // 4) * 4
        type_text("7*6=")
        pump(None, 0.8)
        send("sendkey meta_l-c", 0.5)
        shot("calculator-42")
        tx, ty = 380, 440
        go(tx, ty)
        click()
        type_text("echo got ")
        send("sendkey meta_l-v", 0.4)
        type_text("\n")
        expect("got 42", "the Calculator result did not reach the clipboard")
        go(fx + fw // 2, fy + title_h // 2)
        click()
        cw = fw - 2 * round(8 * scale)
        content_h = fh - title_h
        top = round(8 * scale) + int(content_h * 0.24) + round(6 * scale)
        ch = (content_h - top - round(8 * scale) - 4 * round(6 * scale)) // 5
        cell = (cw - 3 * round(6 * scale)) // 4
        go(fx + round(8 * scale) + cell // 2, fy + title_h + top + ch // 2)
        click()
        send("sendkey meta_l-c", 0.5)
        go(tx, ty)
        click()
        type_text("echo now ")
        send("sendkey meta_l-v", 0.4)
        type_text("\n")
        expect("now 0", "clicking C on the Calculator did not clear it")
        go(fx + fw // 2, fy + title_h // 2)
        click()
        send("sendkey meta_l-w", 0.8)
        expect(r"desktop: calculator\.app \(process \d+\) ended with status 0", "closing the window did not end Calculator")
        type_text("/Applications/calculator.app\n")
        expect("desktop: Calculator opened window", "Calculator did not open a second time")
        pump(None, 1)
        send("sendkey meta_l-q", 0.8)
        expect(r"desktop: calculator\.app \(process \d+\) ended", "Cmd-Q did not quit Calculator")
        dock = [int(v) for v in re.findall(rb"desktop: dock at ([\d ]+)", out)[-1].split()]
        go(dock[1], dock[-1])
        click()
        m = expect(r"launchpad: (\d+) apps, (\d+) installed, (\d+) with their own icons", "the Launchpad did not open from the dock")
        assert int(m.group(2)) >= 4, f"the Launchpad found only {m.group(2)} installed apps"
        assert int(m.group(3)) >= 5, f"only {m.group(3)} apps showed their own icons"
        pump(None, 1)
        shot("launchpad")
        type_text("calc")
        pump(None, 0.5)
        type_text("\n")
        expect("desktop: Calculator opened window", "typing in the Launchpad and Enter did not open Calculator")
        pump(None, 1)
        send("sendkey meta_l-q", 0.8)
        expect(r"desktop: calculator\.app \(process \d+\) ended", "Cmd-Q did not quit Calculator from the Launchpad")
        go(dock[1], dock[-1])
        click()
        expect("desktop: Launchpad opened", "the Launchpad did not open a second time")
        send("sendkey esc", 0.8)
        expect("desktop: Launchpad closed", "Esc did not close the Launchpad")
        def from_launchpad(query, title):
            go(dock[1], dock[-1])
            click()
            expect("desktop: Launchpad opened", "the Launchpad did not open")
            pump(None, 0.6)
            type_text(query + "\n")
            m = expect(title + r" opened window (\d+) at (-?\d+) (-?\d+) (\d+)x(\d+)", f"{title} did not open from the Launchpad")
            pump(None, 1.2)
            return [int(v) for v in m.groups()]

        _, ex, ey, ew, eh = from_launchpad("textedit", "TextEdit")
        type_text("hello bramble\nsecond line")
        send("sendkey meta_l-s", 0.8)
        send("sendkey meta_l-t", 0.8)
        type_text("tab two")
        send("sendkey meta_l-s", 0.8)
        send("sendkey ctrl-tab", 0.6)
        type_text("!")
        send("sendkey meta_l-s", 0.8)
        shot("textedit")
        send("sendkey meta_l-q", 0.8)
        expect(r"desktop: textedit\.app \(process \d+\) ended with status 0", "TextEdit did not quit")
        _, sx, sy, sw, sh = from_launchpad("sketch", "Sketch")
        cy0 = sy + title_h + round(44 * scale)
        go(sx + 80, cy0 + 60)
        send("mouse_button 1", 0.2)
        for i in range(1, 7):
            go(sx + 80 + i * 40, cy0 + 60 + (i % 2) * 50)
        send("mouse_button 0", 0.4)
        go(sx + 12 + 24 * 1 + 6 + 12, sy + title_h + 22)
        click()
        go(sx + 120, cy0 + 160)
        send("mouse_button 1", 0.2)
        go(sx + 320, cy0 + 200)
        send("mouse_button 0", 0.4)
        send("sendkey meta_l-s", 0.8)
        shot("sketch")
        send("sendkey meta_l-q", 0.8)
        expect(r"desktop: sketch\.app \(process \d+\) ended with status 0", "Sketch did not quit")
        _, mx, my, mw, mh = from_launchpad("mines", "Mines")
        go(mx + mw // 2, my + title_h + round(44 * scale) + (mh - title_h - round(44 * scale)) // 2)
        click()
        shot("mines")
        send("sendkey meta_l-q", 0.8)
        expect(r"desktop: mines\.app \(process \d+\) ended with status 0", "Mines did not quit")
        go(tx, ty)
        click()
        type_text("cat Documents/Untitled\\ 2.txt; cat Documents/Untitled.txt; ls Pictures\n")
        expect("tab two", "TextEdit did not save the second tab")
        expect("hello bramble\r\nsecond line!", "TextEdit did not save the document (or Ctrl+Tab did not switch back to the first tab)")
        expect("Sketch 1.bmp", "Sketch did not save the drawing")
        type_text("/Applications/preview.app Pictures/Sketch\\ 1.bmp\n")
        expect("Preview opened window", "Preview did not open the drawing")
        pump(None, 1.5)
        _, _, px = shot("preview")
        send("sendkey meta_l-q", 0.8)
        expect(r"desktop: preview\.app \(process \d+\) ended with status 0", "Preview did not quit")
        go(tx, ty)
        click()
        type_text("/Applications/preview.app /System/Library/Documents/sample.pdf\n")
        m = expect(r"Preview opened window (\d+) at (-?\d+) (-?\d+) (\d+)x(\d+)", "Preview did not open the PDF")
        fx, fy, fw, fh = (int(v) for v in m.groups()[1:])
        pump(None, 4)

        def samples(px):
            return [px(x, y) for y in range(max(fy + title_h, 0), min(fy + fh, HEIGHT), 4) for x in range(max(fx, 0), min(fx + fw, WIDTH), 4)]

        first = samples(shot("preview-pdf-1")[2])
        colourful = sum(1 for p in first if max(p) - min(p) > 80)
        if colourful < 100:
            raise AssertionError(f"Preview did not draw the PDF page ({colourful} coloured samples)")
        send("sendkey right", 0.5)
        pump(None, 4)
        second = samples(shot("preview-pdf-2")[2])
        changed = sum(1 for a, b in zip(first, second) if a != b)
        if changed < 100:
            raise AssertionError(f"the right arrow did not turn to page 2 ({changed} samples changed)")
        send("sendkey meta_l-q", 0.8)
        expect(r"desktop: preview\.app \(process \d+\) ended with status 0", "Preview did not quit after the PDF")
        print("\nPASS: Calculator, TextEdit, Sketch, Mines and Preview open as windows from the Launchpad and the Terminal, take keys, clicks and the clipboard, save files, show and page through a PDF, show their own icons, and quit")
    except AssertionError as e:
        print(f"\nFAIL: {e}")
        sys.exit(1)
    finally:
        proc.kill()
        shutil.rmtree(tmp, ignore_errors=True)


if __name__ == "__main__":
    main()
