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
            pump(None, 0.2)

    def type_text(text):
        for k in keys(text):
            send(f"sendkey {k}", 0.05)

    def keep(name):
        got = shot(name)
        if os.environ.get("BRAMBLE_SHOTS"):
            shutil.copy(os.path.join(tmp, name + ".ppm"), os.environ["BRAMBLE_SHOTS"])
        return got

    def click():
        send("mouse_button 1", 0.15)
        send("mouse_button 0", 0.5)

    def shot(name):
        path = os.path.join(tmp, name + ".ppm")
        for _ in range(2):
            send(f"screendump {path}", 0.5)
            for _ in range(60):
                if os.path.exists(path) and os.path.getsize(path) >= WIDTH * HEIGHT * 3:
                    break
                pump(None, 0.1)
            if os.path.exists(path):
                break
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
        m = expect_re(r"desktop: Terminal opened window (\d+) at (-?\d+) (-?\d+) (\d+)x(\d+)", "the Terminal app did not open a window")
        expect("terminal: tab 1 opened", "no Terminal tab after login")
        tw, tx0, ty0, tfw, tfh = (int(v) for v in m.groups())
        m = expect_re(r"terminal: window \d+ grid (\d+) (\d+) (\d+) (\d+) \d+x\d+ in (\d+)x(\d+)", "the Terminal app did not lay out its grid")
        gx, gy, cw, ch, _, sh = (int(v) for v in m.groups())
        title_h = tfh - sh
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
        expect("st=130", "Ctrl-C did not stop sleep in the Terminal app")
        pump(None, 1)
        _, _, px = shot("desktop")
        assert bright(px(WIDTH // 2, 8)) < 160, "menu bar missing"
        whites = sum(1 for x in range(tx0 + 40, tx0 + tfw - 40, 20) for y in range(ty0 + title_h + 260, ty0 + tfh - 20, 20) if px(x, y) == (255, 255, 255))
        assert whites > 50, f"terminal window not drawn ({whites} white samples)"
        send("mouse_move -3000 -3000", 0.3)
        pos = [0, 0]

        def go(x, y):
            send(f"mouse_move {x - pos[0]} {y - pos[1]}", 0.3)
            pos[0], pos[1] = x, y

        go(tx0 + gx + cw * 2 + cw // 2, ty0 + title_h + gy + ch * 2 + ch // 2)
        for _ in range(2):
            send("mouse_button 1", 0.08)
            send("mouse_button 0", 0.08)
        send("sendkey meta_l-c", 0.3)
        send("sendkey meta_l-v", 0.3)
        send("sendkey ret", 0.3)
        expect("hello: command not found", "double-click, Cmd+C and Cmd+V did not paste the word")
        send("sendkey meta_l-n", 0.8)
        expect("terminal: tab 2 opened", "Cmd+N did not open a second Terminal window")
        m = expect_re(r"terminal: window (\d+) grid", "the second Terminal window did not lay out")
        second = m.group(1).decode()
        send("sendkey meta_l-w", 0.8)
        expect("terminal: tab 2 closed", "Cmd+W did not close the tab in the second window")
        expect(f"terminal: window {second} closed", "Cmd+W did not close the second window")
        send("sendkey meta_l-t", 0.8)
        expect("terminal: tab 3 opened", "Cmd+T did not open a terminal tab")
        expect("terminal: tab 3 shown", "the new tab was not shown")
        pump(None, 0.5)
        type_text("echo in-tab-two\n")
        expect("in-tab-two\r\nroot@bramble", "typing did not reach the new tab")
        keep("terminal-tabs")
        send("sendkey ctrl-tab", 0.6)
        expect("terminal: tab 1 shown", "Ctrl+Tab did not switch to the first tab")
        type_text("echo back-in-one\n")
        expect("back-in-one\r\nroot@bramble", "typing did not reach the first tab")
        send("sendkey meta_l-shift-bracket_right", 0.6)
        expect("terminal: tab 3 shown", "Cmd+Shift+] did not switch tabs")
        send("sendkey meta_l-w", 0.8)
        expect("terminal: tab 3 closed", "Cmd+W did not close the tab")
        expect("terminal: tab 1 shown", "closing a tab did not show the other one")
        type_text("echo after-close\n")
        expect("after-close\r\nroot@bramble", "the remaining tab did not take typing")
        type_text("printf '\\e[31mred \\e[32mgreen \\e[34mblue\\e[0m\\n'\n")
        expect("blue", "printf with colours did not run")
        send("sendkey meta_l-comma", 0.8)
        m = expect_re(r"desktop: Terminal opened window \d+ at (-?\d+) (-?\d+) \d+x\d+", "Cmd+, in Terminal did not open a window")
        expect("terminal: settings opened", "Cmd+, in Terminal did not open its settings")
        wx, wy = (int(v) for v in m.groups())
        wy += title_h
        m = expect_re(r"terminal: settings tiles (\d+) (\d+) (\d+) (\d+) font (\d+) (\d+) opacity (\d+) (\d+) (\d+)", "the Terminal settings did not draw its schemes")
        tx, ty, tdx, tdy, jx, jy, ox0, ox1, oy = (int(v) for v in m.groups())
        go(wx + tx + 2 * tdx, wy + ty)
        click()
        expect("terminal: style Midnight, DejaVu Sans Mono", "clicking the Midnight tile did not change the scheme")
        go(wx + jx, wy + jy)
        click()
        expect("terminal: style Midnight, JetBrains Mono", "clicking JetBrains Mono did not change the font")
        go(wx + ox0 + (ox1 - ox0) * 6 // 10, wy + oy)
        click()
        expect("terminal: style Midnight, JetBrains Mono, 12 pt, 7", "clicking the opacity slider did not make the terminal see-through")
        pump(None, 0.6)
        keep("terminal-settings")
        go(wx + 14, wy - title_h + 15)
        click()
        pump(None, 2.5)
        assert b"terminal.app did not close its window" not in out, "closing Terminal Settings with its close button stopped Terminal"
        send("sendkey meta_l-comma", 0.8)
        expect("terminal: settings opened", "Terminal Settings did not open again after its close button")
        send("sendkey meta_l-w", 0.8)
        pump(None, 0.8)
        keep("terminal-styled")
        go(320, 163)
        dock = [int(v) for v in re.findall(rb"desktop: dock at ([\d ]+)", out)[-1].split()]
        files_x, cal_x, settings_x, bin_x, dock_y = dock[0], dock[3], dock[5], dock[-2], dock[-1]
        send(f"mouse_move {settings_x - 320} {dock_y - 163}", 0.3)
        send("mouse_button 1", 0.2)
        send("mouse_button 0", 0.8)
        m = expect_re(r"desktop: System Settings opened window \d+ at (-?\d+) (-?\d+) ", "clicking the dock did not open System Settings")
        sfx, sfy = int(m[1]), int(m[2])
        expect("settings: wifi network Bramble Lab at ", "the Wi-Fi pane did not list networks")
        pump(None, 0.2)
        x, y = map(int, out[mark:].split(b"\n", 1)[0].split())
        x, y = sfx + x, sfy + title_h + y
        keep("settings-wifi")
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
        expect("files: tab 2 opened at /root", "Cmd+T did not open a Files tab")
        pump(None, 0.5)
        keep("files-tabs")
        send("sendkey meta_l-w", 0.8)
        expect("files: tab 1 shown", "closing the Files tab did not show the first one")
        pump(None, 0.5)
        type_text("binme")
        send("sendkey meta_l-i", 0.8)
        expect("files: info for /root/binme.txt: TXT text document", "Cmd+I did not open Get Info for the file")
        expect("files: info window ", "the Info window did not open")
        pump(None, 1.2)
        keep("info")
        send("sendkey esc", 0.6)
        pump(None, 1.2)
        send("sendkey spc", 0.8)
        expect("files: quick look /root/binme.txt", "Space did not Quick Look the file")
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
        def files_frame(path):
            wid = re.findall(rb"files: window (\d+) opened at " + re.escape(path.encode()) + rb"\r?\n", out)[-1].decode()
            return map(int, re.findall(rb"desktop: Files opened window " + wid.encode() + rb" at (-?\d+) (-?\d+) (\d+)x(\d+)", out)[-1])

        fx, fy, fw, fh = files_frame("/root/Desktop/stuff")
        fy += title_h
        pump(None, 0.8)
        drag((fx + 239, fy + 96), (60, 400), 8)
        expect("files: dropped 1 item(s) into /root/Desktop", "dragging a file out of a Files window onto the desktop did not move it there")
        pump(None, 2.5)
        assert "inner.txt" in icons(), "the file dragged to the desktop did not appear there"
        keep("desktop-drop")
        send("sendkey meta_l-w", 0.6)
        rx, ry, rw, rh = files_frame("/root")
        drag(icons()["stuff"], (rx + rw - 60, ry + rh - 50))
        expect("files: dropped 1 item(s) into /root", "dragging a desktop folder into a Files window did not move it")
        pump(None, 2.5)
        assert "stuff" not in icons(), "the folder moved into Files is still on the desktop"
        go(bin_x, dock_y)
        send(f"mouse_move {cal_x - bin_x} 0", 0.3)
        send("mouse_button 1", 0.2)
        send("mouse_button 0", 0.8)
        m = expect_re(r"desktop: Calendar opened window \d+ at (-?\d+) (-?\d+) (\d+)x(\d+)", "clicking the dock did not open the Calendar app")
        cfx, cfy = int(m[1]), int(m[2])
        m = expect_re(r"calendar: settings button (\d+) (\d+)", "the Calendar app did not draw")
        pos[0], pos[1] = cal_x, dock_y
        pump(None, 0.6)
        keep("calendar")
        go(cfx + int(m[1]), cfy + title_h + int(m[2]))
        for dz in [1] * 20 + [-1] * 20:
            send(f"mouse_move 0 0 {dz}", 0.02)
        mark = len(out)
        burst_end = time.time()
        click()
        expect("desktop: sent time to settings.app", "the Calendar app's Date & Time Settings button did not reach the open System Settings")
        caught_up = time.time() - burst_end
        print(f"\ngui-test: Calendar answered a click {caught_up:.2f} s after 40 fast wheel events", flush=True)
        assert caught_up < 6, f"the Calendar app took {caught_up:.1f} s to catch up after fast scrolling"
        expect("desktop: settings pane Date & Time", "the Calendar app's Date & Time Settings button did not open Settings")
        expect("settings: pane Date & Time", "System Settings did not switch to the Date & Time pane")
        pump(None, 0.6)
        keep("settings-time")
        send("sendkey meta_l-spc", 0.6)
        type_text("general")
        pump(None, 0.6)
        send("sendkey ret", 0.6)
        expect("settings: software update shows Bramble ", "the General pane did not show the Software Update status")
        expect("settings: pane General", "Spotlight did not open the General pane of System Settings")
        pump(None, 0.6)
        keep("settings-general")
        sid = re.findall(rb"desktop: System Settings opened window (\d+) at", out)[-1].decode()

        def seen(pattern, start, why, seconds=20):
            end = time.time() + seconds
            while True:
                found = re.findall(pattern.encode(), out[start:])
                if found:
                    return found[-1]
                if time.time() > end:
                    raise AssertionError(f"{why}: did not see {pattern!r}")
                pump(None, 0.2)

        def scales(chosen, why):
            found = expect_re(r"settings: interface scale " + chosen + r", choices at (\d+) ([\d ]+)\r?\n", why)
            return int(found[1]), [int(v) for v in found[2].split()]

        send("sendkey meta_l-spc", 0.6)
        type_text("displays")
        pump(None, 0.6)
        send("sendkey ret", 0.6)
        expect("settings: pane Displays", "Spotlight did not open the Displays pane of System Settings")
        sx0, ys = scales("default", "the Displays pane did not offer the interface scales")
        start = len(out)
        go(sfx + sx0, sfy + title_h + ys[2])
        click()
        expect("desktop: interface scale 1.25", "choosing 125% in Displays did not rescale the desktop")
        fx2, fy2, _, _ = map(int, seen(rf"desktop: window {sid} at (-?\d+) (-?\d+) (\d+)x(\d+) after the scale change", start, "System Settings was not resized for 125%"))
        expect_re(r"settings: content \d+x\d+", "System Settings did not take the new size")
        sx1, ys = scales("125%", "System Settings did not redraw at 125%")
        seen(r"terminal: window \d+ grid", start, "Terminal did not lay out again at 125%")
        pump(None, 0.6)
        keep("scale-125")
        go(fx2 + sx1, fy2 + round(28 * 1.25) + ys[1])
        click()
        expect("desktop: interface scale 1.00", "choosing 100% in Displays did not bring the desktop back to 100%")
        expect_re(r"settings: content \d+x\d+", "System Settings did not take the 100% size")
        scales("100%", "System Settings did not redraw at 100%")
        send("sendkey meta_l-w", 0.8)
        expect_re(r"desktop: settings\.app \(process \d+\) ended", "Cmd+W did not quit System Settings")
        send("sendkey meta_l-spc", 0.6)
        type_text("displays")
        pump(None, 0.6)
        send("sendkey ret", 0.6)
        expect("settings: pane Displays", "Spotlight did not open System Settings at Displays again")
        scales("100%", "the 100% choice was not kept when System Settings started again")
        send("sendkey meta_l-w", 0.8)
        at = (pos[0], pos[1])
        send("sendkey meta_l-spc", 0.6)
        type_text("moni")
        pump(None, 0.6)
        keep("spotlight")
        send("sendkey ret", 0.6)
        expect("desktop: Activity Monitor opened", "Spotlight (Cmd+Space) did not find and open Activity Monitor")
        fx, fy, fw, fh = map(int, re.findall(rb"desktop: Activity Monitor opened window \d+ at (-?\d+) (-?\d+) (\d+)x(\d+)", out)[-1])
        pump(None, 2.2)
        keep("activity-cpu")
        tab = (fx + (fw - 304) // 2 + 114, fy + 48)
        send(f"mouse_move {tab[0] - at[0]} {tab[1] - at[1]}", 0.3)
        click()
        pump(None, 1.2)
        keep("activity-memory")
        at = tab
        send("sendkey meta_l-m", 0.12)
        keep("genie")
        expect("desktop: Minimize animation for window", "Cmd+M did not animate the window into the Dock")
        pump(None, 0.8)
        send("sendkey meta_l-spc", 0.6)
        type_text("activity")
        pump(None, 0.6)
        send("sendkey ret", 0.12)
        keep("genie-back")
        expect("desktop: Restore animation for window", "opening the minimised Activity Monitor did not animate it back")
        pump(None, 0.8)
        green = (fx + 53, fy + 14)
        send(f"mouse_move {green[0] - at[0]} {green[1] - at[1]}", 0.3)
        at = green
        click()
        expect("desktop: Zoom animation for window", "the green button did not animate the zoom")
        pump(None, 0.8)
        keep("zoomed")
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
        send(f"mouse_move {20 - sx} 0", 0.3)
        click()
        at = (20, sy)
        send("sendkey down", 0.3)
        send("sendkey ret", 0.6)
        expect("desktop: About This Bramble opened", "About This Bramble in the logo menu did not open the About window")
        ax, ay, aw, ah = map(int, re.findall(rb"desktop: About This Bramble opened window \d+ at (-?\d+) (-?\d+) (\d+)x(\d+)", out)[-1])
        ab = expect_re(r"about: buttons (\d+) (\d+) and (\d+) (\d+)", "the About app did not draw")
        pump(None, 0.8)
        _, _, px = keep("about")
        # The wordmark is the Bramble green; count its pixels where it is drawn.
        green = sum(1 for y in range(ay + ah // 8, ay + ah // 2) for x in range(ax + aw // 8, ax + aw * 7 // 8) if (lambda p: p[1] > p[0] + 30 and p[1] > p[2] + 20)(px(x, y)))
        assert green > 60, f"the BrambleOS logo is missing from the About window ({green} green pixels)"
        # The About window's first button opens System Information, which announces its own geometry.
        btn = (ax + int(ab[1]), ay + title_h + int(ab[2]))
        send(f"mouse_move {btn[0] - at[0]} {btn[1] - at[1]}", 0.3)
        click()
        expect("desktop: System Information opened", "the System Information button in About did not open the app")
        six, siy = map(int, re.findall(rb"desktop: System Information opened window \d+ at (-?\d+) (-?\d+)", out)[-1])
        pump(None, 1.2)
        keep("system-information")
        at = btn

        def geo(name):
            hits = re.findall(rb"sysinfo: " + name.encode() + rb" at (-?\d+) (-?\d+) (\d+) (\d+)", out)
            assert hits, f"System Information never announced {name}"
            x, y, w, h = map(int, hits[-1])
            x, y = x + six, y + siy + title_h
            return (x + w // 2, y + h // 2)

        for want in ["Overview", "Storage", "Network", "Software", "copy", "save"]:
            assert geo(want), want
        keep("system-information-overview")
        for section in ["Storage", "Memory"]:
            here = geo(section)
            send(f"mouse_move {here[0] - at[0]} {here[1] - at[1]}", 0.3)
            click()
            at = here
            pump(None, 0.8)
            keep("system-information-" + section.lower())
        here = geo("copy")
        send(f"mouse_move {here[0] - at[0]} {here[1] - at[1]}", 0.3)
        at = here
        click()
        expect("sysinfo: report copied", "Copy Report did not put the report on the clipboard")
        pump(None, 0.6)
        keep("system-information-copied")
        send("sendkey down", 0.3)
        expect("sysinfo: section Displays", "the down arrow did not move to Displays")
        send("sendkey down", 0.3)
        expect("sysinfo: section Storage", "the down arrow did not move to Storage")
        pump(None, 0.8)
        keep("system-information-storage-by-key")
        send("sendkey up", 0.3)
        expect("sysinfo: section Displays", "the up arrow did not move back to Displays")
        send("sendkey meta_l-w", 0.6)
        send("sendkey meta_l-shift-q", 0.6)
        send("sendkey ret", 0.6)
        expect("desktop: root logged out", "log out did not finish")
        expect("stats: memory:", "log out did not report the desktop stats")
        expect_re(r"desktop: terminal\.app \(process \d+\) ended", "log out did not end the Terminal app")
        stats = re.findall(rb"stats: ([^\r\n]*)", out)
        report = "\n".join(s.decode(errors="replace") for s in stats) + "\n"
        if os.environ.get("BRAMBLE_SHOTS"):
            open(os.path.join(os.environ["BRAMBLE_SHOTS"], "desktop-stats.txt"), "w").write(report)
        pump(None, 1)
        _, _, px = shot("after")
        assert bright(px(WIDTH // 2, HEIGHT // 6)) > 20, "login screen not shown after log out"
        bad = re.findall(rb"gpu: sim (?:mismatch|cannot show)[^\r\n]*", out)
        assert not bad, "the simulated display engine differs from the CPU compositor: " + bad[0].decode(errors="replace")
        if b"desktop: composited by the display engine" in out:
            assert b"gpu: sim check" in out, "the simulated display engine was never checked"
        print("\nPASS: login screen, wrong password, terminal window, Ctrl-C, copy and paste, Cmd+N and Cmd+W, terminal tabs (Cmd+T, Ctrl+Tab, Cmd+Shift+], Cmd+W), Terminal settings (scheme, font, opacity), a Files tab, Get Info, Quick Look, Bin (Cmd+Delete, dock Bin, Put Back, Empty Bin), desktop folder (icons, drag to the Bin, drag out of and into Files), dock, Wi-Fi join with Option-3 in the password, Files, Calendar, Spotlight, Activity Monitor tabs, minimise, restore and zoom animations, input menu, Control Centre, interface scale 125% and 100% live from Displays (kept when Settings restarts), About with the BrambleOS logo, System Information (sections, copy, arrow keys), log out")
        return 0
    except AssertionError as e:
        print(f"\nFAIL: {e}")
        return 1
    finally:
        proc.kill()
        proc.wait()


if __name__ == "__main__":
    sys.exit(main())
