#!/usr/bin/env python3
import os
import re
import select
import shutil
import socket
import struct
import subprocess
import sys
import tempfile
import time
import zlib

WIDTH, HEIGHT = 1280, 720
TIMEOUT = 600
PROMPT = "root@bramble ~ # "
NAMES = {
    " ": "spc", "\n": "ret", "/": "slash", ".": "dot", "-": "minus", "=": "equal", ";": "semicolon", "'": "apostrophe",
    "$": "shift-4", "%": "shift-5", "#": "shift-3", "|": "shift-backslash", "(": "shift-9", ")": "shift-0", "*": "shift-8",
    "&": "shift-7", "_": "shift-minus", "~": "shift-grave_accent", "\"": "shift-apostrophe", ":": "shift-semicolon",
    "{": "shift-bracket_left", "}": "shift-bracket_right", "[": "bracket_left", "]": "bracket_right", "<": "shift-comma", ">": "shift-dot", ",": "comma",
}


def png(ppm, path):
    with open(ppm, "rb") as f:
        data = f.read()
    m = re.match(rb"P6\s+(\d+)\s+(\d+)\s+(\d+)\s", data)
    w, h = int(m.group(1)), int(m.group(2))
    body = data[m.end() : m.end() + w * h * 3]
    raw = b"".join(b"\0" + body[y * w * 3 : (y + 1) * w * 3] for y in range(h))

    def chunk(kind, payload):
        return struct.pack(">I", len(payload)) + kind + payload + struct.pack(">I", zlib.crc32(kind + payload) & 0xFFFFFFFF)

    with open(path, "wb") as f:
        f.write(b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0)) + chunk(b"IDAT", zlib.compress(raw, 6)) + chunk(b"IEND", b""))
    return w, body


class Guest:
    def __init__(self, qemu, tmp):
        self.sock = os.path.join(tmp, "monitor")
        cmd = ["nice", "-n", "10"] + qemu + ["-global", f"bcm2835-fb.xres={WIDTH}", "-global", f"bcm2835-fb.yres={HEIGHT}", "-monitor", f"unix:{self.sock},server,nowait"]
        self.proc = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        self.tmp = tmp
        self.out = b""
        self.mark = 0
        self.mon = None
        self.pos = (0, 0)
        self.deadline = time.time() + TIMEOUT

    def pump(self, until, seconds):
        end = min(self.deadline, time.time() + seconds)
        while time.time() < end:
            if until is not None and until.encode() in self.out[self.mark :]:
                return True
            r, _, _ = select.select([self.proc.stdout], [], [], 0.05)
            if r:
                chunk = os.read(self.proc.stdout.fileno(), 65536)
                if not chunk:
                    break
                self.out += chunk
                sys.stdout.write(chunk.decode(errors="replace"))
                sys.stdout.flush()
        return until is None or until.encode() in self.out[self.mark :]

    def expect(self, text, why, seconds=30):
        if not self.pump(text, seconds):
            raise AssertionError(f"{why}: did not see {text!r}")
        self.mark = self.out.index(text.encode(), self.mark) + len(text)

    def expect_re(self, pattern, why, seconds=30):
        end = time.time() + seconds
        while True:
            m = re.search(pattern.encode(), self.out[self.mark :])
            if m:
                self.mark += m.end()
                return [g.decode() for g in m.groups()]
            if time.time() > end:
                raise AssertionError(f"{why}: did not see {pattern!r}")
            self.pump(None, 0.2)

    def last(self, pattern):
        f = re.findall(pattern.encode(), self.out)
        if not f:
            raise AssertionError(f"no {pattern!r} in the log")
        return f[-1].decode()

    def send(self, line, wait=0.1):
        if self.mon is None:
            for _ in range(50):
                try:
                    self.mon = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
                    self.mon.connect(self.sock)
                    break
                except OSError:
                    time.sleep(0.1)
            self.send("mouse_move -3000 -3000", 0.3)
        self.mon.sendall(line.encode() + b"\n")
        self.pump(None, wait)

    def type(self, text):
        for c in text:
            self.send(f"sendkey {NAMES.get(c, f'shift-{c.lower()}' if c.isupper() else c)}", 0.05)

    def key(self, k, wait=0.5):
        self.send(f"sendkey {k}", wait)

    def click(self, x, y, wait=0.8):
        self.send(f"mouse_move {x - self.pos[0]} {y - self.pos[1]}", 0.3)
        self.pos = (x, y)
        self.send("mouse_button 1", 0.1)
        self.send("mouse_button 0", wait)

    def run(self, line, want, why, seconds=20):
        self.mark = len(self.out)
        self.type(line + "\n")
        self.expect(want, why, seconds)
        self.expect(PROMPT, f"{why}: no prompt after it", seconds)

    def shot(self, shots, name):
        self.pump(None, 1.0)
        ppm = os.path.join(self.tmp, name + ".ppm")
        self.send(f"screendump {ppm}", 0.5)
        for _ in range(100):
            if os.path.exists(ppm) and os.path.getsize(ppm) >= WIDTH * HEIGHT * 3:
                break
            self.pump(None, 0.1)
        path = os.path.join(shots, name + ".png")
        w, body = png(ppm, path)
        print(f"\n== screenshot {path}")
        return lambda x, y: tuple(body[(y * w + x) * 3 : (y * w + x) * 3 + 3])

    def close(self):
        if self.proc.poll() is None:
            self.proc.kill()
        self.proc.wait()


def main():
    shots, qemu = os.path.abspath(sys.argv[1]), sys.argv[2:]
    os.makedirs(shots, exist_ok=True)
    tmp = tempfile.mkdtemp(prefix="bramble-zsh-gui-")
    g = Guest(qemu, tmp)
    try:
        g.expect("desktop: ", "the desktop did not start", 120)
        g.pump(None, 1.5)
        g.type("root\n")
        g.expect("desktop: root logged in", "login failed")
        opened = g.mark
        tx, ty, tw, tfh = (int(v) for v in g.expect_re(r"desktop: Terminal opened window \d+ at (-?\d+) (-?\d+) (\d+)x(\d+)\r?\n", "the Terminal app did not open"))
        g.mark = opened
        g.expect("terminal: tab 1 opened", "no Terminal tab")
        sh = int(g.expect_re(r"terminal: window \d+ grid \d+ \d+ \d+ \d+ \d+x\d+ in \d+x(\d+)\r?\n", "the Terminal did not lay out")[0])
        title_h = tfh - sh
        g.mark = opened
        g.expect(PROMPT, "the Terminal did not start zsh with the macOS prompt", 30)
        g.pump(None, 0.5)
        g.run("echo $0 $SHELL $ZSH_VERSION $TERM", "-zsh /bin/zsh 5.9.2 xterm-256color", "the Terminal's shell is not a login zsh")
        g.run("echo ${HISTFILE:t} $HISTSIZE $SAVEHIST; [[ :$PATH: == *:/usr/bin:* && :$PATH: == *:/bin:* ]] && echo path-ok", "\npath-ok", "the zsh settings from /etc are missing")
        g.mark = len(g.out)
        g.type("echo one two")
        g.key("alt-left", 0.2)
        g.key("alt-left", 0.2)
        g.type("A")
        g.key("end", 0.2)
        g.type(" B")
        g.key("home", 0.2)
        g.key("delete", 0.2)
        g.type("e")
        g.key("ret")
        g.expect("\nAone two B", "Option-left, End, Home and Delete did not edit the line")
        g.expect(PROMPT, "no prompt after editing")
        g.mark = len(g.out)
        g.key("up", 0.4)
        g.key("ret")
        g.expect("\nAone two B", "the up arrow did not recall the last line")
        g.expect(PROMPT, "no prompt after recalling")
        g.mark = len(g.out)
        g.type("sleep 30\n")
        g.pump(None, 1.0)
        start = time.time()
        g.key("ctrl-c")
        g.expect(PROMPT, "Ctrl-C did not stop sleep", 5)
        if time.time() - start > 4:
            raise AssertionError("Ctrl-C took too long")
        g.mark = len(g.out)
        g.type("sleep 3\n")
        g.pump(None, 1.0)
        g.key("ctrl-z")
        g.expect("suspended", "Ctrl-Z did not stop the job", 5)
        g.expect(PROMPT, "no prompt after Ctrl-Z")
        start = time.time()
        g.run("fg", "continued", "fg did not finish the job")
        if time.time() - start < 1:
            raise AssertionError("fg did not wait for sleep to finish")
        g.mark = len(g.out)
        g.type("cd /usr/share/zsh\n")
        g.expect("root@bramble zsh # ", "the prompt did not show the folder after cd")
        g.mark = len(g.out)
        g.type("cd\n")
        g.expect(PROMPT, "cd home did not show the prompt")
        px = g.shot(shots, "zsh-light")
        inside = px(tx + tw // 2, ty + title_h + sh // 2)
        if sum(inside) < 300:
            raise AssertionError(f"the light Terminal is dark inside ({inside})")
        dock = [int(v) for v in g.last(r"desktop: dock at ([\d ]+)").split()]
        g.click(dock[5], dock[-1], 1.0)
        g.expect("desktop: System Settings opened", "System Settings did not open")
        g.expect("settings: panes at ", "System Settings did not draw its panes")
        g.pump(None, 0.8)
        found = re.findall(rb"desktop: System Settings opened window \d+ at (-?\d+) (-?\d+) (\d+)x(\d+)", g.out)[-1]
        sx, sy, sw, sh2 = (int(v) for v in found)
        top = sy + sh2 - int(re.search(rb"settings: content \d+x(\d+)", g.out[g.out.rindex(b"System Settings opened") :]).group(1))
        panes = [int(v) for v in g.last(r"settings: panes at ([\d ]+)").split()]
        order = g.last(r"settings: pane order ([^\r\n]+)").split("|")
        g.click(sx + panes[0], top + panes[1 + order.index("Appearance")])
        g.expect("settings: appearance tiles at ", "the Appearance pane did not draw")
        tiles = [int(v) for v in g.last(r"settings: appearance tiles at ([\d ]+)").split()]
        g.click(sx + tiles[2], top + tiles[3], 1.0)
        g.key("meta_l-q", 1.0)
        g.click(tx + tw // 2, ty + title_h // 2, 1.0)
        asked = g.mark = len(g.out)
        g.key("meta_l-n", 1.0)
        g.expect_re(r"desktop: Terminal opened window \d+ at ", "Cmd-N did not open a second Terminal window")
        g.mark = asked
        g.expect(PROMPT, "the second Terminal window did not start zsh", 30)
        g.run("print -P \"shell %N in %~, history in ${HISTFILE/$HOME/~}\"", "shell -zsh in ~, history in ~/.zsh_history", "the second window is not a login zsh")
        g.mark = len(g.out)
        g.type("chsh\n")
        g.expect("The login shell for root is /bin/zsh", "chsh did not show the shell")
        g.expect(PROMPT, "no prompt after chsh")
        g.shot(shots, "zsh-dark")
        g.mark = len(g.out)
        g.type("exit\n")
        g.expect_re(r"terminal: (tab|window) \d+ closed", "exit did not close the Terminal window", 10)
        print(f"\nPASS: the Terminal app starts a login zsh with the macOS prompt and /etc settings; Option-left, Home, End, Delete, the up arrow, Ctrl-C, Ctrl-Z and fg work in it; a second window in dark mode starts zsh too; screenshots in {shots}")
    finally:
        g.close()
        shutil.rmtree(tmp, ignore_errors=True)


main()
