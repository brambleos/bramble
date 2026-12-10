#!/usr/bin/env python3
import importlib.util
import os
import re
import select
import shutil
import socket
import subprocess
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.dont_write_bytecode = True
spec = importlib.util.spec_from_file_location("netfs_test", os.path.join(HERE, "netfs-test.py"))
nt = importlib.util.module_from_spec(spec)
spec.loader.exec_module(nt)

WIDTH, HEIGHT = 1280, 720
TIMEOUT = 900
SECRET = "wonderland"
NAMES = {"/": "slash", ".": "dot", ":": "shift-semicolon", "@": "shift-2", " ": "spc", "-": "minus", "\n": "ret", "\t": "tab", "?": "shift-slash", "=": "equal", "_": "shift-minus", ">": "shift-dot", "'": "apostrophe"}
nt.FAKE = {"Test NAS": {"host": "testnas.local", "ip": "10.0.2.2", "smb": 1445, "model": "Xserve"}}
LAN_SOURCE = "10.0.2.77"


class Lan(nt.FakeLan):
    def send_udp(self, dst_mac, src_ip, *rest, **kw):
        super().send_udp(dst_mac, LAN_SOURCE, *rest, **kw)


def keys(text):
    return [NAMES.get(c, f"shift-{c.lower()}" if c.isupper() else c) for c in text]


class Guest:
    def __init__(self, qemu, tmp, shots):
        self.lan = Lan()
        self.sock = os.path.join(tmp, "monitor")
        net = [
            "-netdev", "user,id=u0",
            "-netdev", f"socket,id=s0,udp=127.0.0.1:{self.lan.port},localaddr=127.0.0.1:{self.lan.qemu_port}",
            "-netdev", "hubport,id=hp0,hubid=0",
            "-netdev", "hubport,id=hp1,hubid=0,netdev=u0",
            "-netdev", "hubport,id=hp2,hubid=0,netdev=s0",
            "-device", "usb-net,netdev=hp0",
        ]
        cmd = ["nice", "-n", "10"] + qemu + net + ["-global", f"bcm2835-fb.xres={WIDTH}", "-global", f"bcm2835-fb.yres={HEIGHT}", "-monitor", f"unix:{self.sock},server,nowait"]
        self.proc = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        self.tmp = tmp
        self.shots = shots
        self.out = b""
        self.mark = 0
        self.mon = None
        self.pos = (0, 0)
        self.deadline = time.time() + TIMEOUT

    def pump(self, until, seconds):
        end = min(self.deadline, time.time() + seconds)
        while time.time() < end:
            if until is not None and until.encode() in self.out[self.mark:]:
                return True
            r, _, _ = select.select([self.proc.stdout], [], [], 0.05)
            if r:
                chunk = os.read(self.proc.stdout.fileno(), 65536)
                if not chunk:
                    break
                self.out += chunk
                sys.stdout.write(chunk.decode(errors="replace"))
                sys.stdout.flush()
        return until is None or until.encode() in self.out[self.mark:]

    def expect(self, text, why, seconds=60):
        if not self.pump(text, seconds):
            raise AssertionError(f"{why}: did not see {text!r}")
        self.mark = self.out.index(text.encode(), self.mark) + len(text)

    def expect_re(self, pattern, why, seconds=60):
        end = time.time() + seconds
        while True:
            m = re.search(pattern.encode(), self.out[self.mark:])
            if m:
                self.mark += m.end()
                return [g.decode() for g in m.groups()]
            if time.time() > end:
                raise AssertionError(f"{why}: did not see {pattern!r}")
            self.pump(None, 0.2)

    def last(self, pattern):
        found = re.findall(pattern.encode(), self.out)
        if not found:
            raise AssertionError(f"no {pattern!r} in the log")
        f = found[-1]
        return [x.decode() for x in f] if isinstance(f, tuple) else f.decode()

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
        for k in keys(text):
            self.send(f"sendkey {k}", 0.05)

    def key(self, k, wait=0.8):
        self.send(f"sendkey {k}", wait)

    def move(self, x, y):
        self.send(f"mouse_move {x - self.pos[0]} {y - self.pos[1]}", 0.3)
        self.pos = (x, y)

    def click(self, x, y, wait=0.6):
        self.move(x, y)
        self.send("mouse_button 1", 0.1)
        self.send("mouse_button 0", wait)

    def serial(self, text):
        self.proc.stdin.write(text.encode())
        self.proc.stdin.flush()

    def shell(self, command, expect, why, seconds=30):
        self.serial(command + "\n")
        self.expect(expect, why, seconds)

    def shot(self, name):
        self.pump(None, 0.8)
        path = os.path.join(self.shots, name + ".ppm")
        if os.path.exists(path):
            os.remove(path)
        self.send(f"screendump {path}", 0.5)
        for _ in range(60):
            if os.path.exists(path) and os.path.getsize(path) >= WIDTH * HEIGHT * 3:
                break
            self.pump(None, 0.1)
        print(f"\n== screenshot {path}")

    def close(self):
        if self.proc.poll() is None:
            self.proc.kill()
        self.proc.wait()
        self.lan.close()


def evidence(line):
    print(f"\n== {line}")


def main():
    qemu = sys.argv[1:]
    if not qemu:
        raise SystemExit("usage: files-netfs-test.py QEMU-COMMAND...")
    shots = os.path.abspath(os.environ.get("BRAMBLE_SHOTS", os.path.join(HERE, "..", "build", "files-netfs-shots")))
    os.makedirs(shots, exist_ok=True)
    tmp = tempfile.mkdtemp(prefix="bramble-files-netfs-")
    nt.start_servers()
    g = Guest(qemu, tmp, shots)
    try:
        run(g)
        if SECRET.encode() in g.out:
            raise AssertionError("the password appeared in the log")
        evidence("the password never appeared in the serial log")
    finally:
        g.close()
        nt.stop_servers()
        shutil.rmtree(tmp, ignore_errors=True)
    print("\nfiles network test: all passed")


def run(g):
    g.expect("desktop: ", "the desktop did not start", 120)
    g.pump(None, 1.5)
    g.type("root\n")
    g.expect("desktop: root logged in", "login failed")
    _, _, _, tfh = (int(v) for v in g.expect_re(r"desktop: Terminal opened window \d+ at (-?\d+) (-?\d+) (\d+)x(\d+)", "the Terminal app did not open"))
    sh = int(g.expect_re(r"terminal: window \d+ grid \d+ \d+ \d+ \d+ \d+x\d+ in \d+x(\d+)", "the Terminal did not lay out")[0])
    title_h = tfh - sh
    end = time.time() + 90
    while b"dhcp: eth0 received an acknowledgement" not in g.out:
        if time.time() > end:
            raise AssertionError("no DHCP lease on the simulated USB network")
        g.pump(None, 0.5)
    g.serial("root\n")
    g.pump(None, 0.5)
    g.serial("root\n")
    g.pump(None, 1.0)
    g.shell("echo hello from files > /root/hello.txt; echo made=$?", "made=0", "could not make the test file")
    dock = [int(v) for v in g.last(r"desktop: dock at ([\d ]+)").split()]
    g.click(dock[0], dock[-1], 1.0)
    wid = g.expect_re(r"files: window (\d+) opened at /root", "clicking the dock did not open Files")[0]
    fx, fy, fw, fh = (int(v) for v in g.last(r"desktop: Files opened window " + wid + r" at (-?\d+) (-?\d+) (\d+)x(\d+)"))
    fy += title_h

    def at(x, y):
        return fx + int(x), fy + int(y)

    def sheet(panel):
        line = g.last(r"files: sheet " + panel + r" at ([^\r\n]*)").split()
        hits = {line[i]: (int(line[i + 1]), int(line[i + 2])) for i in range(4, len(line) - 2, 3)}
        return hits

    def sidebar():
        line = g.last(r"files: sidebar ([^\r\n]*)")
        return {n: (int(x), int(y)) for n, x, y in re.findall(r"([^|@]+)@(\d+),(\d+)", line)}

    g.expect("files: network servers: Test NAS", "Files did not find the server advertised over mDNS", 60)
    g.pump(None, 1.0)
    side = sidebar()
    if "Test NAS" not in side:
        raise AssertionError(f"Test NAS is not in the sidebar: {side}")
    evidence("mDNS server Test NAS listed under Shared in the sidebar")

    g.key("meta_l-k")
    g.expect("files: sheet connect to server", "Cmd+K did not open Connect to Server")
    g.shot("connect-empty")
    g.type("smb://10.0.2.2:1445/public\n")
    g.expect("files: connected smb://10.0.2.2:1445/public at /Volumes/public", "the guest share did not connect", 90)
    g.expect("files: at /Volumes/public", "Files did not open the new share")
    g.pump(None, 1.0)
    if "public" not in sidebar():
        raise AssertionError("the share is not in the sidebar")
    evidence("Cmd+K smb://10.0.2.2:1445/public mounted as guest and shown under Locations")
    g.shot("share-mounted")

    g.key("meta_l-shift-h")
    g.expect("files: at /root", "Shift-Cmd-H did not go home")
    g.pump(None, 0.8)
    g.type("hello")
    g.key("meta_l-c")
    g.click(*at(*sidebar()["public"]))
    g.expect("files: at /Volumes/public", "clicking the share in the sidebar did not open it")
    g.key("meta_l-v")
    g.expect("files: copying done", "pasting onto the share did not finish", 60)
    got = nt.docker("exec", nt.SMB_A, "cat", "/srv/public/hello.txt", check=False)
    if got != "hello from files\n":
        raise AssertionError(f"the server did not get the file: {got!r}")
    evidence("hello.txt copied onto the share in Files and read back on the server")
    g.shot("share-copied")

    g.key("meta_l-e")
    g.expect("files: ejected /Volumes/public", "Cmd+E did not eject the share")
    g.pump(None, 1.0)
    if "public" in sidebar():
        raise AssertionError("the ejected share is still in the sidebar")
    evidence("Cmd+E ejected the share")

    g.key("meta_l-k")
    g.expect("files: sheet connect to server", "Cmd+K did not open the sheet again")
    g.pump(None, 0.8)
    g.click(*at(*sheet("connect")["plus"]))
    g.expect("files: favourite server added: smb://10.0.2.2:1445/public", "+ did not add a favourite")
    g.type("smb://alice@10.0.2.2:1446/private\n")
    g.expect("files: sheet asks for a name and password for 10.0.2.2:1446 (name alice)", "no password dialog for the signing-required server", 90)
    g.shot("auth")
    g.type("nope\n")
    g.expect("files: 10.0.2.2:1446 refused alice (Auth)", "a wrong password was not refused", 90)
    g.expect("files: sheet asks for a name and password", "the dialog did not ask again after a wrong password")
    g.shot("auth-wrong")
    g.type(SECRET)
    g.pump(None, 0.5)
    g.click(*at(*sheet("auth")["remember"]))
    g.expect("files: remember this password on", "clicking Remember did not tick it")
    g.shot("auth-filled")
    g.key("ret", 0.5)
    g.expect("files: connected smb://alice@10.0.2.2:1446/private at /Volumes/private", "the password did not connect the share", 90)
    g.expect("files: at /Volumes/private", "Files did not open the private share")
    evidence("signing-required server: password dialog, wrong password refused, retried and mounted")

    g.key("meta_l-i", 1.2)
    info = g.expect_re(r"files: info share ([^\r\n]*)", "Get Info did not describe the share")[0]
    for want in ("Kind: SMB share", "Server: smb://alice@10.0.2.2:1446/private", "Signing: Signed", "Connected as: alice", "Status: Connected"):
        if want not in info:
            raise AssertionError(f"Get Info lacks {want!r}: {info}")
    evidence("Get Info: " + info)
    g.shot("share-info")
    g.key("esc", 1.0)

    g.shell("keychain list; echo kc=$?", "kc=0", "keychain list failed")
    if not re.search(rb"smb://10\.0\.2\.2:1446\s+alice", g.out):
        raise AssertionError("the password was not saved in the keychain")
    evidence("the password is in alice's keychain entry for smb://10.0.2.2:1446")

    g.key("meta_l-e")
    g.expect("files: ejected /Volumes/private", "Cmd+E did not eject the private share")
    g.key("meta_l-k")
    g.expect("files: sheet connect to server", "Cmd+K did not open the sheet a third time")
    start = g.mark
    g.type("smb://10.0.2.2:1446/private\n")
    g.expect("files: connected smb://alice@10.0.2.2:1446/private at /Volumes/private", "reconnecting with the saved password failed", 90)
    if b"sheet asks for a name and password" in g.out[start:]:
        raise AssertionError("reconnecting asked for the password again")
    evidence("reconnected to the signing-required server with no prompt, using the keychain")
    g.key("meta_l-e")
    g.expect("files: ejected /Volumes/private", "the reconnected share did not eject")

    g.pump(None, 1.0)
    g.click(*at(*sidebar()["Test NAS"]))
    g.expect("files: at network:Test NAS", "clicking Test NAS did not open it")
    g.expect_re(r"files: Test NAS has \d+ share\(s\): ([^\r\n]*)", "the server's shares were not listed", 90)
    shares = g.last(r"files: Test NAS has \d+ share\(s\): ([^\r\n]*)")
    if "public" not in shares or "IPC$" in shares:
        raise AssertionError(f"wrong share list: {shares}")
    evidence(f"Test NAS shares as folders: {shares}")
    g.shot("network-server")
    bar = g.last(r"files: bar Connected as: Guest button (\d+) (\d+)")
    g.click(*at(*bar))
    g.expect("files: sheet asks for a name and password for testnas.local:1445", "Connect As… did not open the password dialog")
    g.type("alice\t" + SECRET + "\n")
    g.expect("files: Test NAS now connected as alice", "Connect As… did not sign in", 90)
    g.pump(None, 1.0)
    evidence("Connect As… signed in to Test NAS as alice")
    g.shot("network-server-alice")
    g.type("public")
    g.key("meta_l-o", 0.8)
    g.expect("files: open share public on Test NAS", "opening a share in the server view did nothing")
    g.expect("files: connected smb://alice@testnas.local:1445/public at /Volumes/public", "opening the share did not mount it", 90)
    g.expect("files: at /Volumes/public", "Files did not show the share it mounted")
    evidence("opening a share folder in the Network view mounted it")

    nt.docker("stop", "-t", "1", nt.SMB_A)
    evidence("server bnfs-smb-a stopped")
    g.expect("files: /Volumes/public Server connection interrupted", "Files did not show the interruption", 90)
    g.pump(None, 1.5)
    if "public (interrupted)" not in sidebar():
        raise AssertionError("the sidebar does not mark the share as interrupted")
    g.shot("share-interrupted")
    nt.docker("start", nt.SMB_A)
    nt.listening(nt.SMB_A, 445)
    g.expect("files: /Volumes/public is back online", "the share did not come back", 120)
    evidence("interrupted state shown in the bar and sidebar, then back online")
    g.key("meta_l-e")
    g.expect("files: ejected /Volumes/public", "the share did not eject after reconnecting")

    g.key("meta_l-k")
    g.expect("files: sheet connect to server", "Cmd+K did not open the sheet for a bare host")
    g.type("10.0.2.2:1445\n")
    g.expect("files: sheet choose shares on 10.0.2.2:1445", "a bare host did not offer its shares", 90)
    g.shot("choose")
    g.key("esc")
    g.expect("files: sheet connect to server", "Cancel in the share list did not go back")
    g.type("smb://10.0.2.2:1999/x\n")
    g.expect("files: could not connect to smb://10.0.2.2:1999/x: ", "an unreachable server gave no error", 90)
    g.shot("connect-error")
    g.key("esc")
    g.expect("files: sheet closed", "Esc did not close the sheet")
    evidence("bare host lists shares to choose; an unreachable server is explained in plain words")

    g.click(dock[5], dock[-1], 1.0)
    g.expect("desktop: System Settings opened", "System Settings did not open")
    g.expect("settings: panes at ", "System Settings did not draw its panes")
    g.pump(None, 0.8)
    sx, sy, sw, sh2 = (int(v) for v in g.last(r"desktop: System Settings opened window \d+ at (-?\d+) (-?\d+) (\d+)x(\d+)"))
    top = sy + sh2 - int(g.last(r"settings: content \d+x(\d+)"))
    panes = [int(v) for v in g.last(r"settings: panes at ([\d ]+)").split()]
    g.click(sx + panes[0], top + panes[1 + 5])
    g.expect("settings: appearance tiles at ", "the Appearance pane did not draw")
    tiles = [int(v) for v in g.last(r"settings: appearance tiles at ([\d ]+)").split()]
    g.click(sx + tiles[2], top + tiles[3], 1.0)
    g.key("meta_l-q", 1.0)
    g.click(fx + fw // 2, fy - title_h // 2, 1.0)
    g.key("meta_l-k")
    g.expect("files: sheet connect to server", "Cmd+K did not open the sheet in dark mode")
    g.shot("dark-connect")
    g.type("smb://bob@10.0.2.2:1446/private\n")
    g.expect("files: sheet asks for a name and password for 10.0.2.2:1446 (name bob)", "no password dialog in dark mode", 90)
    g.shot("dark-auth")
    g.key("esc")
    g.key("esc")
    g.key("meta_l-shift-k")
    g.expect("files: at network:", "Shift-Cmd-K did not open Network")
    g.shot("dark-network")
    g.click(*at(*sidebar()["Test NAS"]))
    g.expect_re(r"files: Test NAS has \d+ share", "the dark server view did not list shares", 90)
    g.shot("dark-network-server")
    g.key("meta_l-k")
    g.type("smb://10.0.2.2:1446/private\n")
    g.expect("files: connected smb://alice@10.0.2.2:1446/private at /Volumes/private", "dark-mode reconnect failed", 90)
    g.pump(None, 1.0)
    g.shot("dark-share")
    g.key("meta_l-i", 1.2)
    g.expect("files: info share ", "Get Info did not open in dark mode")
    g.shot("dark-share-info")
    g.key("esc", 1.0)
    g.key("meta_l-e")
    g.expect("files: ejected /Volumes/private", "the dark-mode share did not eject")
    g.shell("mount; echo mt=$?", "mt=0", "mount failed")
    if re.search(rb"on /Volumes/\S+ \(smbfs", g.out[g.out.rfind(b"echo mt="):]):
        raise AssertionError("a share is still mounted at the end")


if __name__ == "__main__":
    main()
