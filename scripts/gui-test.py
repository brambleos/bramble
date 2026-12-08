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
NAMES = {"/": "slash", ">": "shift-dot", "'": "apostrophe", "\\": "backslash", "[": "bracket_left", " ": "spc", "-": "minus", ".": "dot", "\n": "ret", "$": "shift-4", "?": "shift-slash", "=": "equal", ";": "semicolon"}


def keys(text):
    return [NAMES.get(c, f"shift-{c.lower()}" if c.isupper() else c) for c in text]


def pixels(path):
    data = open(path, "rb").read()
    m = re.match(rb"P6\s+(\d+)\s+(\d+)\s+255\s", data)
    w, h = int(m[1]), int(m[2])
    body = data[m.end():]
    return w, h, lambda x, y: tuple(body[(y * w + x) * 3:(y * w + x) * 3 + 3])


def main():
    qemu = sys.argv[1:]
    tmp = tempfile.mkdtemp(prefix="bramble-gui-")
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

    def type_text(text):
        for k in keys(text):
            send(f"sendkey {k}", 0.05)

    def keep(name):
        shot(name)
        if os.environ.get("BRAMBLE_SHOTS"):
            shutil.copy(os.path.join(tmp, name + ".ppm"), os.environ["BRAMBLE_SHOTS"])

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
        return pixels(path)

    def bright(p):
        return sum(p) / 3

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
        w, h, px = shot("login")
        assert (w, h) == (WIDTH, HEIGHT), f"screen is {w}x{h}"
        assert bright(px(WIDTH // 2, HEIGHT - 2)) > 20, "login screen is black"
        type_text("wrong\n")
        expect("desktop: login failed for root", "a wrong password was accepted")
        pump(None, 2.5)
        type_text("root\n")
        expect("desktop: root logged in", "login with the default password failed")
        expect("desktop: terminal 1 opened", "no terminal window after login")
        pump(None, 1)
        type_text("echo hello from bramble\n")
        expect("hello from bramble\r\nroot@bramble", "the terminal did not run echo")
        type_text("echo junk > binme.txt\n")
        pump(None, 0.5)
        type_text("mkdir Desktop/stuff\n")
        type_text("echo hi > Desktop/note.txt\n")
        type_text("echo in > Desktop/stuff/inner.txt\n")
        pump(None, 0.5)
        type_text("sleep 30\n")
        pump(None, 1)
        send("sendkey ctrl-c", 0.5)
        type_text("echo st=$?\n")
        expect("st=130", "Ctrl-C did not stop sleep in the terminal window")
        pump(None, 1)
        _, _, px = shot("desktop")
        assert bright(px(WIDTH // 2, 8)) < 160, "menu bar missing"
        whites = sum(1 for x in range(300, 900, 20) for y in range(150, 400, 20) if px(x, y) == (255, 255, 255))
        assert whites > 100, f"terminal window not drawn ({whites} white samples)"
        send("mouse_move -320 -197", 0.3)
        for _ in range(2):
            send("mouse_button 1", 0.08)
            send("mouse_button 0", 0.08)
        send("sendkey meta_l-c", 0.3)
        send("sendkey meta_l-v", 0.3)
        send("sendkey ret", 0.3)
        expect("hello: command not found", "double-click, Cmd+C and Cmd+V did not paste the line")
        send("sendkey meta_l-n", 0.5)
        expect("desktop: terminal 2 opened", "Cmd+N did not open a second terminal")
        send("sendkey meta_l-w", 0.5)
        expect("desktop: terminal 2 closed", "Cmd+W did not close the terminal")
        send("sendkey meta_l-t", 0.8)
        expect("desktop: terminal 3 opened", "Cmd+T did not open a terminal tab")
        expect("desktop: tab 3 shown", "the new tab was not shown")
        pump(None, 0.5)
        type_text("echo in-tab-two\n")
        expect("in-tab-two\r\nroot@bramble", "typing did not reach the new tab")
        keep("terminal-tabs")
        send("sendkey ctrl-tab", 0.6)
        expect("desktop: tab 1 shown", "Ctrl+Tab did not switch to the first tab")
        type_text("echo back-in-one\n")
        expect("back-in-one\r\nroot@bramble", "typing did not reach the first tab")
        send("sendkey meta_l-shift-bracket_right", 0.6)
        expect("desktop: tab 3 shown", "Cmd+Shift+] did not switch tabs")
        send("sendkey meta_l-w", 0.8)
        expect("desktop: tab 1 shown", "closing a tab did not show the other one")
        expect("desktop: terminal 3 closed", "Cmd+W did not close the tab")
        type_text("echo after-close\n")
        expect("after-close\r\nroot@bramble", "the remaining tab did not take typing")
        type_text("printf '\\e[31mred \\e[32mgreen \\e[34mblue\\e[0m\\n'\n")
        expect("blue", "printf with colours did not run")
        send("sendkey meta_l-comma", 0.8)
        expect("desktop: settings pane Terminal in window at ", "Cmd+, in Terminal did not open the Terminal settings")
        pump(None, 0.3)
        wx, wy = map(int, out[mark:].split(b"\n", 1)[0].split())
        expect("settings: terminal tiles ", "the Terminal pane did not draw its schemes")
        pump(None, 0.3)
        v = [int(t) for t in out[mark:].split(b"\n", 1)[0].replace(b"font", b"").replace(b"opacity", b"").split()]
        tx, ty, tdx, tdy, jx, jy, ox0, ox1, oy = v
        pos = [320, 163]

        def go(x, y):
            send(f"mouse_move {x - pos[0]} {y - pos[1]}", 0.3)
            pos[0], pos[1] = x, y

        go(wx + tx + 2 * tdx, wy + ty)
        click()
        expect("desktop: terminal style Midnight, DejaVu Sans Mono", "clicking the Midnight tile did not change the scheme")
        go(wx + jx, wy + jy)
        click()
        expect("desktop: terminal style Midnight, JetBrains Mono", "clicking JetBrains Mono did not change the font")
        go(wx + ox0 + (ox1 - ox0) * 6 // 10, wy + oy)
        click()
        expect("desktop: terminal style Midnight, JetBrains Mono, 12 pt, 7", "clicking the opacity slider did not make the terminal see-through")
        pump(None, 0.6)
        keep("terminal-settings")
        send("sendkey meta_l-w", 0.8)
        pump(None, 0.8)
        keep("terminal-styled")
        go(320, 163)
        dock = [int(v) for v in re.findall(rb"desktop: dock at ([\d ]+)", out)[-1].split()]
        files_x, cal_x, settings_x, bin_x, dock_y = dock[0], dock[3], dock[5], dock[-2], dock[-1]
        send(f"mouse_move {settings_x - 320} {dock_y - 163}", 0.3)
        send("mouse_button 1", 0.2)
        send("mouse_button 0", 0.8)
        expect("desktop: System Settings opened", "clicking the dock did not open System Settings")
        expect("desktop: wifi network Bramble Lab at ", "the Wi-Fi pane did not list networks")
        pump(None, 0.2)
        x, y = map(int, out[mark:].split(b"\n", 1)[0].split())
        send(f"mouse_move {x - settings_x} {y - dock_y}", 0.3)
        send("mouse_button 1", 0.1)
        send("mouse_button 0", 0.4)
        type_text("bramble")
        send("sendkey alt-3", 0.2)
        type_text("123\n")
        expect("wifi: connected to Bramble Lab", "joining a network from Settings failed (or Option-3 closed the password box)")
        send(f"mouse_move {files_x - x} {dock_y - y}", 0.3)
        send("mouse_button 1", 0.2)
        send("mouse_button 0", 0.8)
        expect(" opened at /root", "clicking the dock did not open Files")
        send("sendkey meta_l-t", 0.8)
        expect(" opened at /root", "Cmd+T did not open a Files tab")
        expect("desktop: tab ", "the Files tab was not shown")
        pump(None, 0.5)
        keep("files-tabs")
        send("sendkey meta_l-w", 0.8)
        expect("desktop: tab ", "closing the Files tab did not show the first one")
        pump(None, 0.5)
        type_text("binme")
        send("sendkey meta_l-i", 0.8)
        expect("desktop: info for /root/binme.txt: TXT text document", "Cmd+I did not open Get Info for the file")
        expect("desktop: info window ", "the Info window did not open")
        pump(None, 1.2)
        keep("info")
        send("sendkey esc", 0.6)
        pump(None, 1.2)
        send("sendkey spc", 0.8)
        expect("desktop: quick look /root/binme.txt", "Space did not Quick Look the file")
        pump(None, 0.6)
        keep("quick-look")
        send("sendkey spc", 0.8)
        pump(None, 0.5)
        send("sendkey meta_l-backspace", 0.8)
        expect("files: moved 1 item(s) to the Bin", "Cmd+Delete did not move the file to the Bin (or Space did not close Quick Look)")
        pump(None, 2)
        keep("bin-full")
        send(f"mouse_move {bin_x - files_x} 0", 0.3)
        click()
        expect(" opened at /root/.Bin", "clicking the dock Bin did not open the Bin")
        pump(None, 0.8)
        keep("bin-window")
        type_text("binme")
        send("sendkey meta_l-backspace", 0.8)
        expect("files: put back 1 item(s)", "Cmd+Delete in the Bin did not put the file back")
        send("sendkey meta_l-w", 0.8)
        pump(None, 2)
        type_text("binme")
        send("sendkey meta_l-backspace", 0.8)
        expect("files: moved 1 item(s) to the Bin", "the put-back file could not be binned again")
        send("sendkey meta_l-shift-backspace", 0.8)
        send("sendkey ret", 0.8)
        expect("files: deleting done", "Empty Bin did not finish")
        pos = [bin_x, dock_y]

        def icons():
            line = re.findall(rb"desktop: icons ([^\r\n]*)", out)[-1].decode()
            return {n: (int(x) + int(w) // 2, int(y) + 30) for n, x, y, w, h in re.findall(r"([^|@]+)@(-?\d+),(-?\d+),(\d+),(\d+)", line)}

        def drag(a, b, steps=5):
            go(*a)
            send("mouse_button 1", 0.15)
            for k in range(1, steps + 1):
                go(a[0] + (b[0] - a[0]) * k // steps, a[1] + (b[1] - a[1]) * k // steps)
            send("mouse_button 0", 0.6)

        desk = icons()
        assert "note.txt" in desk and "stuff" in desk, f"files in ~/Desktop are not on the desktop: {desk}"
        pump(None, 0.5)
        keep("desktop-icons")
        drag(desk["note.txt"], (bin_x, dock_y))
        expect("files: moved 1 item(s) to the Bin", "dragging a desktop file onto the dock Bin did not bin it")
        pump(None, 1.5)
        desk = icons()
        assert "note.txt" not in desk, "the binned file is still on the desktop"
        go(*desk["stuff"])
        send("mouse_button 1", 0.08)
        send("mouse_button 0", 0.08)
        send("mouse_button 1", 0.08)
        send("mouse_button 0", 0.5)
        expect(" opened at /root/Desktop/stuff", "double-clicking a desktop folder did not open it")
        fx, fy, fw, fh = map(int, re.findall(rb"desktop: Files \d+ at /root/Desktop/stuff frame (-?\d+) (-?\d+) (\d+) (\d+)", out)[-1])
        pump(None, 0.8)
        drag((fx + 239, fy + 96), (60, 400), 8)
        expect("files: dropped 1 item(s) into /root/Desktop", "dragging a file out of a Files window onto the desktop did not move it there")
        pump(None, 2.5)
        assert "inner.txt" in icons(), "the file dragged to the desktop did not appear there"
        keep("desktop-drop")
        send("sendkey meta_l-w", 0.6)
        rx, ry, rw, rh = map(int, re.findall(rb"desktop: Files \d+ at /root frame (-?\d+) (-?\d+) (\d+) (\d+)", out)[-1])
        drag(icons()["stuff"], (rx + rw - 60, ry + rh - 50))
        expect("files: dropped 1 item(s) into /root", "dragging a desktop folder into a Files window did not move it")
        pump(None, 2.5)
        assert "stuff" not in icons(), "the folder moved into Files is still on the desktop"
        go(bin_x, dock_y)
        send(f"mouse_move {cal_x - bin_x} 0", 0.3)
        send("mouse_button 1", 0.2)
        send("mouse_button 0", 0.8)
        expect("desktop: Calendar opened", "clicking the dock did not open Calendar")
        at = (cal_x, dock_y)
        send("sendkey meta_l-spc", 0.6)
        type_text("moni")
        pump(None, 0.6)
        keep("spotlight")
        send("sendkey ret", 0.6)
        expect("desktop: Monitor opened", "Spotlight (Cmd+Space) did not find and open Monitor")
        ix, wx, sx, cx, sy = map(int, re.findall(rb"desktop: status items at (\d+) (\d+) (\d+) (\d+) (\d+)", out)[-1])
        send(f"mouse_move {ix - at[0]} {sy - at[1]}", 0.3)
        click()
        keep("input-menu")
        send(f"mouse_move 30 {64 - sy}", 0.3)
        click()
        expect("desktop: keyboard layout British", "choosing British in the input menu did not switch the layout")
        send(f"mouse_move {cx - ix - 30} {sy - 64}", 0.3)
        click()
        pump(None, 0.5)
        keep("control-centre")
        send("sendkey esc", 0.5)
        send(f"mouse_move {sx - cx} 0", 0.3)
        click()
        type_text("cal")
        pump(None, 0.5)
        send("sendkey ret", 0.6)
        pump(None, 0.5)
        at = (sx, sy)
        send("sendkey meta_l-shift-q", 0.6)
        send("sendkey ret", 0.6)
        expect("desktop: terminal 1 closed", "log out did not close the terminal")
        expect("desktop: root logged out", "log out did not finish")
        pump(None, 1)
        _, _, px = shot("after")
        assert bright(px(WIDTH // 2, HEIGHT // 6)) > 20, "login screen not shown after log out"
        print("\nPASS: login screen, wrong password, terminal window, Ctrl-C, copy and paste, Cmd+N and Cmd+W, terminal tabs (Cmd+T, Ctrl+Tab, Cmd+Shift+], Cmd+W), Terminal settings (scheme, font, opacity), a Files tab, Get Info, Quick Look, Bin (Cmd+Delete, dock Bin, Put Back, Empty Bin), desktop folder (icons, drag to the Bin, drag out of and into Files), dock, Wi-Fi join with Option-3 in the password, Files, Calendar, Spotlight, input menu, Control Centre, log out")
        return 0
    except AssertionError as e:
        print(f"\nFAIL: {e}")
        return 1
    finally:
        proc.kill()
        proc.wait()


if __name__ == "__main__":
    sys.exit(main())
