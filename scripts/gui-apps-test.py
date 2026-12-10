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

TIMEOUT = 480
WIDTH, HEIGHT = 1280, 720
NAMES = {"!": "shift-1", " ": "spc", "-": "minus", ".": "dot", "\n": "ret", "/": "slash", "*": "shift-8", "=": "equal", "+": "shift-equal", ";": "semicolon", "\\": "backslash", "|": "shift-backslash", ">": "shift-dot"}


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
        for _ in range(3):
            send(f"screendump {path}", 0.5)
            for _ in range(150):
                if os.path.exists(path) and os.path.getsize(path) >= WIDTH * HEIGHT * 3:
                    break
                pump(None, 0.1)
            if os.path.exists(path):
                break
        if not os.path.exists(path):
            raise AssertionError(f"no screenshot for {name}" + (" (the test ran out of time)" if time.time() >= deadline else ""))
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
        expect("terminal: tab 1 opened", "no Terminal window after login")
        pump(None, 1)
        type_text("rm /Applications/calculator.app; mv /System/Applications/terminal.app Documents/\n")
        expect("rm: cannot remove '/Applications/calculator.app': Permission denied", "a built-in app could be removed")
        expect("mv: cannot move '/System/Applications/terminal.app' to 'Documents/': Permission denied", "a built-in app could be moved")
        type_text("cp /Applications/mines.app Documents/; rm Documents/mines.app; rm Documents/mines.app\n")
        expect("rm: cannot remove 'Documents/mines.app': No such file", "a copy of a built-in app outside Applications could not be removed")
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

        def to_terminal():
            d = [int(v) for v in re.findall(rb"desktop: dock at ([\d ]+)", out)[-1].split()]
            go(d[2], d[-1])
            click()
            pump(None, 0.6)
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

        def tiles():
            m = expect(r"launchpad: tiles ([^\r\n]*)", "the Launchpad did not list its tiles")
            found = {}
            for part in m.group(1).decode().split("; "):
                name, at = part.rsplit("@", 1)
                x, y = at.split(",")
                found[name] = (int(x), int(y))
            return found

        go(dock[1], dock[-1])
        click()
        m = expect(r"launchpad: \d+ apps, \d+ installed, \d+ with their own icons, (\d+) folders, (\d+) hidden", "the Launchpad did not open with folders")
        folders = int(m.group(1))
        assert folders >= 1, "the Launchpad has no Utilities folder"
        t = tiles()
        assert "Utilities" in t and "Activity Monitor" not in t, f"Activity Monitor is not in the Utilities folder: {sorted(t)}"
        assert not any(n.lower().startswith(("dropbear", "dbclient", "nano")) for n in t), f"Dropbear tools show in the Launchpad: {sorted(t)}"
        pump(None, 0.5)
        go(*t["Utilities"])
        click()
        expect(r"launchpad: opened folder Utilities with \d+ apps", "clicking the Utilities folder did not open it")
        pump(None, 0.8)
        shot("launchpad-folder")
        send("sendkey esc", 0.8)
        t = tiles()
        a, b = t["Calculator"], t["Mines"]
        go(*a)
        send("mouse_button 1", 0.3)
        for k in range(1, 9):
            go(a[0] + (b[0] - a[0]) * k // 8, a[1] + (b[1] - a[1]) * k // 8)
            pump(None, 0.1)
        pump(None, 0.4)
        send("mouse_button 0", 0.8)
        expect(r"launchpad: made folder Folder from Mines and Calculator", "dropping Calculator on Mines did not make a folder")
        send("sendkey esc", 0.8)
        expect("desktop: Launchpad closed", "Esc did not close the Launchpad after the drag")
        go(dock[1], dock[-1])
        click()
        m = expect(r"launchpad: \d+ apps, \d+ installed, \d+ with their own icons, (\d+) folders", "the Launchpad did not reopen")
        assert int(m.group(1)) == folders + 1, "the new folder was not kept"
        t = tiles()
        go(*t["Folder"])
        click()
        expect(r"launchpad: opened folder Folder with 2 apps", "the new folder did not open")
        m = expect(r"launchpad: folder title at (\d+),(\d+)", "the folder title was not placed")
        go(int(m.group(1)), int(m.group(2)))
        click()
        for _ in range(6):
            send("sendkey backspace", 0.1)
        type_text("Games\n")
        expect(r"launchpad: renamed folder Folder to Games", "the folder could not be renamed")
        pump(None, 0.6)
        shot("launchpad-games")
        send("sendkey esc", 0.6)
        send("sendkey esc", 0.8)
        expect("desktop: Launchpad closed", "Esc did not close the Launchpad after renaming")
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
        fx = int(expect(r"desktop: menu bar [^\r\n]*File at (\d+), Edit at \d+", "TextEdit did not put its own File and Edit menus in the menu bar").group(1))
        type_text("hello bramble\nsecond line")
        send("sendkey meta_l-shift-t", 0.8)
        send("sendkey ret", 0.8)
        expect(r"textedit: Untitled is now plain text", "Make Plain Text in TextEdit did not convert the document")
        send("sendkey meta_l-s", 0.8)
        send("sendkey ret", 0.8)
        expect(r"textedit: saved [^\r\n]*/Documents/Untitled\.txt", "the Save sheet in TextEdit did not save Untitled.txt")
        go(fx, 11)
        click()
        send("sendkey down", 0.3)
        send("sendkey down", 0.3)
        send("sendkey ret", 0.8)
        expect(r"desktop: menu item 116 sent to textedit\.app", "File > New Tab in TextEdit's own menu did not reach TextEdit")
        type_text("tab two")
        send("sendkey meta_l-s", 0.8)
        send("sendkey ret", 0.8)
        expect(r"textedit: saved [^\r\n]*/Documents/Untitled 2\.rtf", "the Save sheet in TextEdit did not save the second tab as rich text")
        send("sendkey ctrl-tab", 0.6)
        type_text("!")
        send("sendkey meta_l-s", 0.8)
        shot("textedit")
        send("sendkey meta_l-q", 0.8)
        expect(r"desktop: textedit\.app \(process \d+\) ended with status 0", "TextEdit did not quit")
        _, sx, sy, sw, sh = from_launchpad("sketch", "Sketch")

        def at(px, py):
            return sx + round(px * scale), sy + title_h + round(py * scale)

        def tap(px, py):
            go(*at(px, py))
            click()

        def swatch(i):
            tap(504 + (i % 10) * 23 + 10, 9 + (i // 10) * 24 + 10)

        def stroke(points):
            go(*at(*points[0]))
            send("mouse_button 1", 0.2)
            for p in points[1:]:
                go(*at(*p))
            send("mouse_button 0", 0.4)

        swatch(3)
        tap(132, 19)
        stroke([(60 + i * 40, 130 + (i % 2) * 40) for i in range(8)])
        tap(235, 19)
        tap(274, 34)
        tap(468, 34)
        swatch(5)
        tap(412, 34)
        swatch(8)
        tap(356, 49)
        stroke([(130, 240), (230, 290), (330, 330)])
        tap(274, 34)
        tap(205, 49)
        swatch(6)
        stroke([(400, 190), (470, 250), (560, 320)])
        tap(162, 19)
        swatch(7)
        tap(480, 255)
        send("sendkey meta_l-z", 0.4)
        send("sendkey meta_l-shift-z", 0.4)
        send("sendkey meta_l-s", 0.8)
        shot("sketch")
        tap(40, 49)
        send("sendkey meta_l-shift-s", 0.8)
        send("sendkey meta_l-q", 0.8)
        expect(r"desktop: sketch\.app \(process \d+\) ended with status 0", "Sketch did not quit")
        _, mx, my, mw, mh = from_launchpad("mines", "Mines")
        go(mx + mw // 2, my + title_h + round(44 * scale) + (mh - title_h - round(44 * scale)) // 2)
        click()
        shot("mines")
        send("sendkey meta_l-q", 0.8)
        expect(r"desktop: mines\.app \(process \d+\) ended with status 0", "Mines did not quit")
        # The dock: drag an icon to a new place, then right-click it and quit.
        dock = [int(v) for v in re.findall(rb"desktop: dock at ([\d ]+)", out)[-1].split()]
        before = len(dock)
        go(dock[-2], dock[-1])
        send("mouse_button 1", 0.2)
        go(dock[1], dock[-1])
        pump(None, 0.3)
        send("mouse_button 0", 0.6)
        dock = [int(v) for v in re.findall(rb"desktop: dock at ([\d ]+)", out)[-1].split()]
        assert len(dock) == before, f"dragging a dock icon changed the number of icons ({before} to {len(dock)})"
        go(dock[-2], dock[-1])
        send("mouse_button 3", 0.2)
        send("mouse_button 0", 0.6)
        pump(None, 0.4)
        shot("dock-menu")
        send("sendkey esc", 0.4)
        _, nx, ny, nw, nh = from_launchpad("notes", "Notes")
        type_text("shopping list\nmilk\neggs")
        pump(None, 1.6)
        send("sendkey meta_l-n", 0.8)
        type_text("second note")
        pump(None, 1.6)
        shot("notes")
        send("sendkey meta_l-q", 0.8)
        expect(r"desktop: notes\.app \(process \d+\) ended with status 0", "Notes did not quit")
        to_terminal()
        type_text("cat Documents/Untitled\\ 2.rtf; cat Documents/Untitled.txt; ls Pictures\n")
        expect("tab two", "TextEdit did not save the second tab")
        expect("hello bramble\r\nsecond line!", "TextEdit did not save the document (or Ctrl+Tab did not switch back to the first tab)")
        expect("Sketch 1.bmp", "Sketch did not save the drawing")
        expect("Sketch 2.bmp", "Sketch did not save the flipped copy with Cmd+Shift+S")
        type_text("mkdir Broken Slow; echo iVBORw0KGgpicmFtYmxlLXRlc3QtY3Jhc2g= | base64 -d > Broken/crash.png; echo /9j/4AAQSkZJRgABAQAAAQABAAD/wAARCABA | base64 -d > Broken/damaged.jpg; echo iVBORw0KGgpicmFtYmxlLXRlc3QtaGFuZw== | base64 -d > Slow/hang.png; ls Broken Slow\n")
        expect(r"crash\.png\s+damaged\.jpg", "the broken test pictures were not written")
        expect(r"hang\.png", "the slow test picture was not written")
        type_text("cat Notes/*.txt\n")
        expect("shopping list\r\nmilk\r\neggs", "Notes did not save the first note")
        expect("second note", "Notes did not save the second note")
        type_text("cat /proc/meminfo /proc/1/status /proc/net/dev\n")
        expect(r"MemTotal:\s+\d+ kB", "/proc/meminfo did not give the memory")
        expect(r"Kind:\s+Kernel", "/proc/1/status did not describe the kernel")
        expect(r"face \|bytes", "/proc/net/dev did not list the network interfaces")
        type_text("nano n.txt\n")
        pump(None, 3.0)
        type_text("line one\nline two")
        send("sendkey up", 0.4)
        send("sendkey end", 0.4)
        type_text("X")
        pump(None, 0.8)
        shot("nano")
        send("sendkey ctrl-o", 0.8)
        send("sendkey ret", 1.0)
        send("sendkey ctrl-x", 1.5)
        type_text("cat n.txt\n")
        expect("line oneX\r\nline two", "nano did not save the text, or the arrow keys did not move in it")
        type_text("cp Pictures/Sketch\\ 2.bmp Desktop/drop.bmp; cp Pictures/Sketch\\ 1.bmp Desktop/spare.bmp\n")
        expect(r"desktop: icons [^\r\n]*spare\.bmp@", "pictures copied to the Desktop did not show as desktop icons")
        type_text("/Applications/preview.app Pictures/Sketch\\ 1.bmp\n")
        vx, vy, vw, vh = (int(v) for v in expect(r"Preview opened window \d+ at (-?\d+) (-?\d+) (\d+)x(\d+)", "Preview did not open the drawing").groups())
        pump(None, 1.5)
        _, _, px = shot("preview")

        def drag(a, b, steps=8):
            go(*a)
            send("mouse_button 1", 0.15)
            for k in range(1, steps + 1):
                go(a[0] + (b[0] - a[0]) * k // steps, a[1] + (b[1] - a[1]) * k // steps)
            send("mouse_button 0", 0.8)

        line = re.findall(rb"desktop: icons ([^\r\n]*)", out)[-1].decode()
        desk = {n: (int(x) + int(w) // 2, int(y) + 30) for n, x, y, w, h in re.findall(r"([^|@]+)@(-?\d+),(-?\d+),(\d+),(\d+)", line)}
        drag(desk["drop.bmp"], (vx + vw // 2, vy + vh // 2))
        expect(r"desktop: dropped 1 item\(s\) on preview\.app", "dropping a desktop picture on Preview did not reach Preview")
        pump(None, 1.5)
        go(vx + round(25 * scale), vy + title_h + round(22 * scale))
        click()
        pump(None, 1.5)
        shot("preview-dropped")
        dock = [int(v) for v in re.findall(rb"desktop: dock at ([\d ]+)", out)[-1].split()]
        drag((vx + round(75 * scale), vy + title_h + round(273 * scale)), (dock[-2], dock[-1]))
        expect(r"desktop: dragged 1 item\(s\) out of window", "dragging the picture out of Preview's sidebar did not carry it out")
        expect(r"files: moved 1 item\(s\) to the Bin", "dropping the picture from Preview on the Bin did not bin it")
        send("sendkey meta_l-q", 0.8)
        expect(r"desktop: preview\.app \(process \d+\) ended with status 0", "Preview did not quit")
        to_terminal()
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
        send("sendkey meta_l-i", 0.8)
        send("sendkey meta_l-r", 1.0)
        pump(None, 3)
        shot("preview-pdf-tools")
        send("sendkey meta_l-q", 0.8)
        expect(r"desktop: preview\.app \(process \d+\) ended with status 0", "Preview did not quit after the PDF")
        pump(None, 1)
        go(dock[0], dock[-1])
        click()
        pump(None, 0.8)
        send("sendkey meta_l-shift-h", 1.0)
        expect(r"files: at /root\r?\n", "clicking the dock did not bring Files forward, or Cmd+Shift+H did not go home")
        pump(None, 1.0)
        type_text("pictures")
        send("sendkey meta_l-o", 1.0)
        expect("files: at /root/Pictures", "Cmd+O did not open the Pictures folder")
        send("sendkey meta_l-3", 1.0)
        expect("files: view Gallery", "Cmd+3 did not switch Files to the gallery view")
        send("sendkey right", 0.6)
        send("sendkey right", 0.6)
        pump(None, 1.5)
        shot("gallery")
        send("sendkey spc", 1.0)
        expect("files: quick look /root/Pictures/Sketch 2.bmp", "Space did not Quick Look the picture picked in the gallery")
        send("sendkey left", 1.0)
        expect(r"files: quick look Sketch 1\.bmp \(1 of 2\)", "the left arrow did not step Quick Look to the other picture")
        pump(None, 0.8)
        shot("quick-look-pictures")
        send("sendkey esc", 0.8)
        send("sendkey meta_l-alt-y", 1.0)
        expect("files: slideshow of 2 pictures from 2", "Cmd+Option+Y did not start a slideshow")
        pump(None, 0.3)
        shot("slideshow-fade")
        expect(r"files: slideshow picture 1 of 2 Sketch 1\.bmp", "the slideshow did not move on by itself", 12)
        pump(None, 1.2)
        shot("slideshow")
        send("sendkey spc", 0.6)
        expect("files: slideshow paused", "Space did not pause the slideshow")
        send("sendkey esc", 0.8)
        expect("files: slideshow ended", "Esc did not end the slideshow")
        pump(None, 0.8)
        shot("after-slideshow")
        send("sendkey meta_l-shift-h", 1.0)
        expect(r"files: at /root\r?\n", "Cmd+Shift+H did not go home before the broken pictures")
        type_text("broken")
        send("sendkey meta_l-o", 1.0)
        expect("files: at /root/Broken", "Cmd+O did not open the Broken folder")
        pump(None, 1.5)
        shot("broken-pictures")
        send("sendkey meta_l-shift-h", 1.0)
        expect(r"files: at /root\r?\n", "the desktop stopped responding after the broken pictures")
        type_text("slow")
        send("sendkey meta_l-o", 0.2)
        expect("files: at /root/Slow", "Cmd+O did not open the Slow folder")
        pump(None, 1.0)
        shot("slow-picture")
        send("sendkey meta_l-shift-h", 0.2)
        expect(r"files: at /root\r?\n", "the desktop did not respond while the decoder was stuck on a picture", 5)
        from_launchpad("calc", "Calculator")
        send("sendkey meta_l-spc", 0.6)
        type_text("activity")
        pump(None, 0.6)
        send("sendkey ret", 0.6)
        ax, ay, aw, ah = (int(v) for v in expect(r"desktop: Activity Monitor opened window \d+ at (-?\d+) (-?\d+) (\d+)x(\d+)", "Spotlight did not open Activity Monitor").groups())
        pump(None, 2.5)
        type_text("calculator")
        pump(None, 1.2)
        first_row = (ax + aw // 2, ay + title_h + round(73 * scale))
        go(*first_row)
        click()
        pump(None, 1.2)
        shot("activity-monitor")
        go(ax + round(28 * scale), ay + title_h + round(20 * scale))
        click()
        expect(r"desktop: Activity Monitor quitting calculator\.app", "Activity Monitor did not quit Calculator through /proc and kill")
        expect(r"desktop: calculator\.app \(process \d+\) ended with status 0", "Calculator did not quit when Activity Monitor asked")
        go(ax + aw - round(60 * scale), ay + title_h + round(20 * scale))
        click()
        send("sendkey esc", 0.4)
        type_text("activity")
        pump(None, 1.2)
        go(*first_row)
        click()
        pump(None, 1.2)
        shot("activity-self")
        file_x = int(re.findall(rb"desktop: menu bar Activity Monitor at \d+, File at (\d+)", out)[-1])
        go(file_x, 11)
        click()
        send("sendkey down", 0.3)
        send("sendkey down", 0.3)
        send("sendkey ret", 0.8)
        expect(r"desktop: Activity Monitor force quitting activity\.app", "Force Quit Process in Activity Monitor's own menu did not reach the desktop")
        expect(r"desktop: activity\.app \(process \d+\) ended with status 137", "Activity Monitor did not stop when force quit")
        send("sendkey meta_l-shift-h", 0.8)
        expect(r"files: at /root\r?\n", "the desktop stopped responding after Activity Monitor was force quit")
        bad = re.findall(rb"gpu: sim (?:mismatch|cannot show)[^\r\n]*", out)
        assert not bad, "the simulated display engine differs from the CPU compositor: " + bad[0].decode(errors="replace")
        if b"desktop: composited by the display engine" in out:
            assert b"gpu: sim check" in out, "the simulated display engine was never checked"
        print("\nPASS: Launchpad keeps apps in folders, makes, renames and keeps a new folder, hides Dropbear and nano; nano edits, moves with the arrow keys and saves in the Terminal; Calculator, TextEdit, Sketch (brush, filled rectangle, oval, flood fill, undo and redo), Mines, Notes and Preview open as windows from the Launchpad and the Terminal, take keys, clicks and the clipboard, save files, show and page through a PDF with page thumbnails, the inspector and rotation, show pictures in the Files gallery, step through them in Quick Look, play a slideshow, survive pictures that crash or hang the sandboxed picture decoder and stay responsive while it works, resize pictures on several threads, pick TextEdit's own menu items, take a picture dropped on Preview and drag it from Preview's sidebar to the Bin, read /proc in the Terminal, let Activity Monitor (now an app reading /proc) quit Calculator and force quit itself, show their own icons, and quit")
    except AssertionError as e:
        print(f"\nFAIL: {e}")
        if os.environ.get("BRAMBLE_SHOTS"):
            try:
                shot("failure")
                shutil.copy(os.path.join(tmp, "failure.ppm"), os.environ["BRAMBLE_SHOTS"])
            except Exception:
                pass
        sys.exit(1)
    finally:
        proc.kill()
        shutil.rmtree(tmp, ignore_errors=True)


if __name__ == "__main__":
    main()
