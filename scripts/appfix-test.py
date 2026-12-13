#!/usr/bin/env python3
import hashlib
import importlib.util
import os
import re
import select
import shutil
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import time
import zlib

HERE = os.path.dirname(os.path.abspath(__file__))
sys.dont_write_bytecode = True


def load(name, file):
    spec = importlib.util.spec_from_file_location(name, os.path.join(HERE, file))
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


at = load("apps_test", "apps-test.py")
nt = load("net_test", "net-test.py")
repo = load("pkgrepo", "pkgrepo.py")
pt = load("preinstall_test", "preinstall-test.py")

WIDTH, HEIGHT = 1280, 720
GUI_PROMPT = "root@bramble ~ # "
NAMES = {
    " ": "spc", "\n": "ret", "/": "slash", ".": "dot", "-": "minus", "=": "equal", ";": "semicolon", "'": "apostrophe",
    "$": "shift-4", "|": "shift-backslash", "&": "shift-7", "_": "shift-minus", ":": "shift-semicolon", ">": "shift-dot",
}
INSTALLED = ["nano", "greet", "pathtool"]
results = []


def fail(why):
    print(f"\nFAIL: {why}")
    raise SystemExit(1)


def passed(what):
    results.append(what)
    print(f"\n== ok: {what}")


def env(name):
    value = os.environ.get(name)
    if not value:
        fail(f"{name} is not set")
    return os.path.abspath(value)


def make_repo(work):
    www = os.path.join(work, "www")
    os.makedirs(www, exist_ok=True)
    key = os.path.join(work, "repo.key")
    if not os.path.exists(key):
        subprocess.run([sys.executable, "-I", os.path.join(HERE, "pkgrepo.py"), "keygen", key], check=True, capture_output=True)
    recipes = os.path.join(work, "recipes")
    with open(recipes, "w") as f:
        f.write(f"greet 1.0 {os.path.join(work, 'greet.app')} says it is ready\n")
        f.write(f"pathtool 1.0 {os.path.join(work, 'pathtool.pkg')} a tool in /usr/bin\n")
    subprocess.run([sys.executable, "-I", os.path.join(HERE, "pkgrepo.py"), "build", recipes, www, key, "100"], check=True, capture_output=True)
    httpd = nt.serve(www)
    return httpd, f"http://10.0.2.2:{httpd.server_address[1]}/", repo.public_key(repo.read_key(key)).hex()


def power_off(g):
    g.send("poweroff\r")
    if not g.wait(rb"input test: done", 60, 0 if b"input test: done" not in g.out else len(g.out)):
        fail("poweroff did not finish")
    try:
        g.proc.wait(30)
    except subprocess.TimeoutExpired:
        fail("QEMU did not exit after poweroff")
    g.close()


def login(g, dhcp=True):
    if not g.wait(rb"bramble login: ", 180, 0):
        fail("no login prompt")
    if dhcp and not g.wait(rb"dhcp: eth0 received an acknowledgement", 90, 0):
        fail("no DHCP lease")
    time.sleep(0.3)
    g.send("root\r")
    if not g.wait(rb"Password: ", 10, 0):
        fail("no password prompt")
    g.send("root\r")
    if not g.wait(re.escape(at.PROMPT), 20, 0):
        fail("root could not log in over the serial line")


def found_everywhere(g, when):
    zsh = "nano --version | head -1; greet; pathtool; which nano greet pathtool; command -v nano greet pathtool; type nano pathtool; whence -p greet; env pathtool; env nano --version | head -1"
    g.check(f"zsh -l -c '{zsh}'", ["GNU nano, version 9.3\r\n", "greet ready", "pathtool ready", "/bin/nano\r\n/bin/greet\r\n/usr/bin/pathtool\r\n/bin/nano\r\n/bin/greet\r\n/usr/bin/pathtool", "nano is /bin/nano", "pathtool is /usr/bin/pathtool", "\n/bin/greet"], 0)
    g.check("sh -c 'command -v nano pathtool && pathtool'", ["/bin/nano\r\n/usr/bin/pathtool\r\npathtool ready"], 0)
    passed(f"{when}: zsh and /bin/sh run nano, greet and pathtool by name; which, command -v, type, whence and env find them")
    g.check("which nano greet pathtool; type greet pathtool", ["/bin/nano\r\n/bin/greet\r\n/usr/bin/pathtool", "greet is /bin/greet", "pathtool is /usr/bin/pathtool"], 0)
    g.check("nano --version; env pathtool; env greet", ["GNU nano, version 9.3", "pathtool ready", "greet ready"], 0)
    passed(f"{when}: the kernel shell runs them by name and its which, type and env find them")
    g.check("cpath exec nano --version; cpath spawn pathtool; cpath spawn greet; cpath exec pathtool", ["GNU nano, version 9.3", "pathtool ready\r\ncpath: spawned pathtool, status 0", "cpath: spawned greet, status 0", "pathtool ready"], 0)
    passed(f"{when}: execvp and posix_spawnp from a C program find them")


def gone_everywhere(g, when):
    text = g.check("ls /bin/nano /bin/greet /usr/bin/pathtool /Packages/nano.app /Packages/greet.app", [], 2)
    if text.count("No such file") != 5:
        fail(f"{when}: some removed files are still there: {text!r}")
    text = g.check("zsh -l -c 'command -v nano greet pathtool'", [], 1)
    for name in INSTALLED:
        if name in text:
            fail(f"{when}: zsh still finds {name}: {text!r}")
    g.check("zsh -l -c 'pathtool'", ["command not found: pathtool"], 127)
    g.check("which nano greet pathtool", [], 1)
    g.check("greet", ["sh: greet: command not found"], 127)
    text = g.check("cpath exec nano --version", ["cpath: execvp nano: "], 127)
    if "GNU nano" in text:
        fail(f"{when}: execvp still ran nano")
    passed(f"{when}: no trace of the removed commands in /bin, /usr/bin, zsh, the kernel shell or execvp")


def card(work, qemu):
    nano = env("APPFIX_NANO")
    usr = env("PORTS_USR")
    stage = os.path.join(work, "card")
    shutil.rmtree(stage, ignore_errors=True)
    os.makedirs(os.path.join(stage, "preinstall"))
    data = open(nano, "rb").read()
    shutil.copy(nano, os.path.join(stage, "preinstall", "nano-9.3.app"))
    with open(os.path.join(stage, "preinstall", "installed"), "w") as f:
        f.write(f"nano\t9.3\t{hashlib.sha512(data).hexdigest()}\n")
    cpio = os.path.join(work, "card.cpio")
    subprocess.run([sys.executable, "-I", os.path.join(HERE, "mkcpio.py"), cpio, f"apps={os.path.join(work, 'apps')}", f"usr=@{usr}"], check=True)
    packs = os.path.join(work, "bramble-packages.cpio")
    subprocess.run([sys.executable, "-I", os.path.join(HERE, "mkcpio.py"), packs, f"preinstall={os.path.join(stage, 'preinstall')}"], check=True)
    sd = os.path.join(work, "card.img")
    pt.make_card(sd, [("config.txt", os.path.join(HERE, "..", "boot", "config.txt")), ("bramble-packages.cpio", packs)])
    httpd, url, key = make_repo(work)
    qemu = qemu + ["-device", f"loader,file={cpio},addr=0x20000000,force-raw=on", "-drive", f"if=sd,format=raw,file={sd}", "-netdev", "user,id=n0", "-device", "usb-net,netdev=n0"]
    try:
        g = at.Guest(qemu)
        if not g.wait(rb"pkg: installed 1 of 1 packages from the card image", 180, 0):
            fail("the preinstalled nano was not put on the card")
        login(g)
        g.check("ls -l /bin/nano; which nano; type nano", ["/bin/nano -> /Packages/nano.app", "/bin/nano\r\n", "nano is /bin/nano"], 0)
        g.check("zsh -l -c 'command -v nano; nano --version | head -1'", ["/bin/nano\r\n", "GNU nano, version 9.3"], 0)
        passed("first start: the package preinstalled from the card image is linked in /bin and found by name")
        g.check(f"pkg repo {url} {key}", ["Repository set"], 0)
        g.check("pkg update", ["2 packages"], 0)
        g.check("pkg install greet pathtool", ["Installed greet 1.0", "Installed pathtool 1.0. (1 files in /usr)"], 0, 120)
        found_everywhere(g, "after pkg install")
        power_off(g)
        g = at.Guest(qemu)
        login(g)
        g.check("ls -l /bin/nano /bin/greet", ["/bin/nano -> /Packages/nano.app", "/bin/greet -> /Packages/greet.app"], 0)
        found_everywhere(g, "after a restart")
        g.check("pkg remove nano greet pathtool", ["Removed nano.", "Removed greet.", "Removed pathtool."], 0, 60)
        gone_everywhere(g, "after pkg remove")
        power_off(g)
        g = at.Guest(qemu)
        login(g, dhcp=False)
        gone_everywhere(g, "after removing and restarting")
        text, _ = g.run("pkg installed")
        if "nano" in text:
            fail(f"the removed preinstalled nano came back after a restart: {text!r}")
        passed("the removed preinstalled nano stays removed after a restart")
        power_off(g)
    finally:
        g.close()
        httpd.shutdown()


def plist(label, args, out):
    items = "".join(f"<string>{a}</string>" for a in args)
    return f'<?xml version="1.0" encoding="UTF-8"?>\n<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">\n<plist version="1.0">\n<dict>\n<key>Label</key><string>{label}</string>\n<key>ProgramArguments</key><array>{items}</array>\n<key>StandardOutPath</key><string>{out}</string>\n<key>StandardErrorPath</key><string>{out}</string>\n</dict>\n</plist>\n'


def ssh_run(port, key, command):
    cmd = ["ssh", "-F", "/dev/null", "-p", str(port), "-o", "StrictHostKeyChecking=no", "-o", "UserKnownHostsFile=/dev/null", "-o", "LogLevel=ERROR", "-o", "ConnectTimeout=60", "-i", key, "-o", "IdentitiesOnly=yes", "-o", "PreferredAuthentications=publickey", "-o", "BatchMode=yes", "root@127.0.0.1", command]
    environ = {k: v for k, v in os.environ.items() if k != "SSH_AUTH_SOCK"}
    try:
        return subprocess.run(cmd, capture_output=True, timeout=120, env=environ)
    except subprocess.TimeoutExpired:
        fail(f"ssh {command} did not finish")


class Drain:
    def __init__(self, g):
        self.g, self.stop = g, False
        self.t = threading.Thread(target=self.loop, daemon=True)
        self.t.start()

    def loop(self):
        while not self.stop and self.g.read(0.1):
            pass

    def end(self):
        self.stop = True
        self.t.join(5)


def remote(work, qemu):
    if not shutil.which("ssh") or not shutil.which("ssh-keygen"):
        fail("ssh and ssh-keygen are needed on this machine")
    apps, usr, system, daemons = env("APPS_DIR"), env("PORTS_USR"), env("SYSTEM_DIR"), env("DAEMONS_DIR")
    stage = os.path.join(work, "remote")
    shutil.rmtree(stage, ignore_errors=True)
    os.makedirs(os.path.join(stage, "apps"))
    os.makedirs(os.path.join(stage, "daemons"))
    for app in ("dropbear.app", "dropbearkey.app", "dbclient.app"):
        shutil.copy(os.path.join(apps, app), os.path.join(stage, "apps", app))
    shutil.copy(os.path.join(work, "apps", "cpath.app"), os.path.join(stage, "apps", "cpath.app"))
    for f in os.listdir(daemons):
        shutil.copy(os.path.join(daemons, f), os.path.join(stage, "daemons", f))
    jobs = {"com.appfix.direct": (["pathtool"], "/tmp/direct.log"), "com.appfix.sh": (["/bin/sh", "-c", "command -v nano pathtool; nano --version | head -1; greet"], "/tmp/sh.log")}
    for label, (args, out) in jobs.items():
        with open(os.path.join(stage, "daemons", label + ".plist"), "w") as f:
            f.write(plist(label, args, out))
    key = os.path.join(stage, "id")
    subprocess.run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-C", "appfix", "-f", key], check=True)
    public = open(key + ".pub").read().strip()
    cpio = os.path.join(work, "remote.cpio")
    subprocess.run([sys.executable, "-I", os.path.join(HERE, "mkcpio.py"), cpio, f"apps={os.path.join(stage, 'apps')}", f"system={system}", f"daemons={os.path.join(stage, 'daemons')}", f"usr=@{usr}"], check=True)
    httpd, url, rkey = make_repo(work)
    with open(os.path.join(work, "recipes"), "a") as f:
        f.write(f"nano 9.3 {env('APPFIX_NANO')} text editor\n")
    subprocess.run([sys.executable, "-I", os.path.join(HERE, "pkgrepo.py"), "build", os.path.join(work, "recipes"), os.path.join(work, "www"), os.path.join(work, "repo.key"), "101"], check=True, capture_output=True)
    port = at.free_port()
    qemu = [a + f",hostfwd=tcp:127.0.0.1:{port}-:22" if a.startswith("user,id=n0") else a for a in qemu]
    qemu += ["-device", f"loader,file={cpio},addr=0x58000000,force-raw=on"]
    g = at.Guest(qemu)
    try:
        login(g, dhcp=False)
        g.check(f"mkdir -p /root/.ssh; echo '{public}' > /root/.ssh/authorized_keys; chmod 700 /root/.ssh; chmod 600 /root/.ssh/authorized_keys", [], 0)
        g.check(f"pkg repo {url} {rkey}", ["Repository set"], 0)
        g.check("pkg update", ["3 packages"], 0)
        g.check("pkg install nano greet pathtool", ["Installed nano 9.3", "Installed greet 1.0", "Installed pathtool 1.0"], 0, 120)
        g.check("sshd start", ["sshd started on port 22"], 0)
        drain = Drain(g)
        r = ssh_run(port, key, "echo path=$PATH; nano --version | head -1; greet; pathtool; command -v nano greet pathtool; type pathtool; cpath exec pathtool")
        text = r.stdout.decode(errors="replace")
        for want in ["path=/usr/bin:/bin:/Packages:/Applications", "GNU nano, version 9.3", "greet ready", "pathtool ready", "/bin/nano\n/bin/greet\n/usr/bin/pathtool", "pathtool is /usr/bin/pathtool"]:
            if want not in text:
                fail(f"over ssh, {want!r} is missing: {r.returncode} {text!r} {r.stderr!r}")
        if r.returncode != 0:
            fail(f"the ssh command ended with {r.returncode}: {text!r} {r.stderr!r}")
        passed("over ssh (zsh -c from dropbear): the PATH has /usr/bin and /Packages, and installed commands run and are found by name")
        r = ssh_run(port, key, "zsh -l -c 'command -v nano pathtool'")
        if b"/bin/nano\n/usr/bin/pathtool" not in r.stdout:
            fail(f"a login zsh over ssh did not find them: {r.stdout!r} {r.stderr!r}")
        drain.end()
        g.check("launchctl kickstart system/com.appfix.direct; launchctl kickstart system/com.appfix.sh; sleep 2; cat /tmp/direct.log /tmp/sh.log", ["pathtool ready", "/bin/nano\r\n/usr/bin/pathtool\r\n GNU nano, version 9.3", "greet ready"], 0)
        passed("launchd jobs run pathtool by name and a /bin/sh job finds nano, pathtool and greet")
        g.check("pkg remove pathtool greet", ["Removed pathtool.", "Removed greet."], 0, 60)
        drain = Drain(g)
        r = ssh_run(port, key, "command -v pathtool greet; pathtool")
        drain.end()
        if r.returncode != 127 or b"pathtool" in r.stdout:
            fail(f"removed commands are still found over ssh: {r.returncode} {r.stdout!r} {r.stderr!r}")
        g.check("rm /tmp/direct.log; launchctl kickstart system/com.appfix.direct; sleep 2; cat /tmp/direct.log", ["the program did not start"], 0)
        if "pathtool ready" in g.out.decode(errors="replace").rsplit("rm /tmp/direct.log", 1)[-1]:
            fail("the launchd job still ran the removed pathtool")
        passed("after pkg remove, ssh and launchd no longer find the removed commands")
        g.check("sshd stop", ["sshd stopped"], 0)
        power_off(g)
    finally:
        g.close()
        httpd.shutdown()


class Screen:
    def __init__(self, qemu, tmp):
        self.sock = os.path.join(tmp, "monitor")
        net = ["-netdev", "user,id=n0", "-device", "usb-net,netdev=n0"]
        cmd = ["nice", "-n", "10"] + qemu + net + ["-global", f"bcm2835-fb.xres={WIDTH}", "-global", f"bcm2835-fb.yres={HEIGHT}", "-monitor", f"unix:{self.sock},server,nowait"]
        self.proc = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        self.tmp = tmp
        self.out = b""
        self.mark = 0
        self.mon = None
        self.pos = (0, 0)
        self.deadline = time.time() + 900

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
            fail(f"{why}: did not see {text!r}")
        self.mark = self.out.index(text.encode(), self.mark) + len(text)

    def expect_re(self, pattern, why, seconds=30):
        end = time.time() + seconds
        while True:
            m = re.search(pattern.encode(), self.out[self.mark :])
            if m:
                self.mark += m.end()
                return [x.decode() for x in m.groups()]
            if time.time() > end:
                fail(f"{why}: did not see {pattern!r}")
            self.pump(None, 0.2)

    def last(self, pattern):
        f = re.findall(pattern.encode(), self.out)
        if not f:
            fail(f"no {pattern!r} in the log")
        return f[-1].decode() if isinstance(f[-1], bytes) else [x.decode() for x in f[-1]]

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

    def serial(self, text):
        self.proc.stdin.write(text.encode())
        self.proc.stdin.flush()

    def shell(self, command, want, why, seconds=60):
        self.mark = len(self.out)
        self.serial(command + "\r")
        self.expect(want, why, seconds)
        self.expect("root@bramble:~# ", f"{why}: no prompt", seconds)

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


def tab_colours(px, tx, top, tw, h):
    left = px(tx + tw // 8, top + 3)
    right = px(tx + tw * 7 // 8, top + 3)
    edge = px(tx + tw // 2 + tw // 8, top + h - 1)
    return left, right, edge


def gui(work, qemu):
    shots = os.path.abspath(os.environ.get("BRAMBLE_SHOTS", os.path.join(work, "shots")))
    os.makedirs(shots, exist_ok=True)
    usr, system, sysapps, daemons = env("PORTS_USR"), env("SYSTEM_DIR"), env("SYSAPPS_DIR"), env("DAEMONS_DIR")
    cpio = os.path.join(work, "gui.cpio")
    subprocess.run([sys.executable, "-I", os.path.join(HERE, "mkcpio.py"), cpio, f"apps={os.path.join(work, 'apps')}", f"system={system}", f"sysapps={sysapps}", f"daemons={daemons}", f"usr=@{usr}"], check=True)
    httpd, url, key = make_repo(work)
    with open(os.path.join(work, "recipes"), "a") as f:
        f.write(f"nano 9.3 {env('APPFIX_NANO')} text editor\n")
    subprocess.run([sys.executable, "-I", os.path.join(HERE, "pkgrepo.py"), "build", os.path.join(work, "recipes"), os.path.join(work, "www"), os.path.join(work, "repo.key"), "102"], check=True, capture_output=True)
    tmp = tempfile.mkdtemp(prefix="bramble-appfix-")
    g = Screen(qemu + ["-device", f"loader,file={cpio},addr=0x20000000,force-raw=on"], tmp)
    try:
        g.expect("desktop: ", "the desktop did not start", 180)
        g.pump(None, 1.5)
        g.type("root\n")
        g.expect("desktop: root logged in", "login failed")
        tid, tx, ty, tw, tfh = (int(v) for v in g.expect_re(r"desktop: Terminal opened window (\d+) at (-?\d+) (-?\d+) (\d+)x(\d+)", "the Terminal app did not open"))
        opened = g.mark
        g.expect("terminal: tab 1 opened", "no Terminal tab")
        sh = int(g.expect_re(r"terminal: window \d+ grid \d+ \d+ \d+ \d+ \d+x\d+ in \d+x(\d+)", "the Terminal did not lay out")[0])
        title_h = tfh - sh
        g.mark = opened
        g.expect(GUI_PROMPT, "the Terminal did not start zsh", 60)
        end = time.time() + 90
        while b"dhcp: eth0 received an acknowledgement" not in g.out:
            if time.time() > end:
                fail("no DHCP lease on the simulated USB network")
            g.pump(None, 0.5)
        g.serial("root\r")
        g.pump(None, 0.5)
        g.serial("root\r")
        g.pump(None, 1.0)
        g.shell(f"pkg repo {url} {key}", "Repository set", "pkg repo failed")
        g.shell("pkg update", "3 packages", "pkg update failed")
        g.shell("pkg install nano greet pathtool", "Installed pathtool 1.0", "pkg install failed", 180)
        g.mark = len(g.out)
        g.type("nano --version | head -1; pathtool; command -v nano greet pathtool; type pathtool\n")
        g.expect("GNU nano, version 9.3", "nano did not run by name in the Terminal", 30)
        g.expect("pathtool ready", "pathtool did not run by name in the Terminal")
        g.expect("/bin/nano\r\n/bin/greet\r\n/usr/bin/pathtool", "command -v did not find them in the Terminal")
        g.expect("pathtool is /usr/bin/pathtool", "type did not find pathtool in the Terminal")
        g.expect(GUI_PROMPT, "no prompt after the commands")
        passed("Terminal app: zsh runs nano and pathtool by name and command -v and type find nano, greet and pathtool")
        g.mark = len(g.out)
        opened = g.mark
        g.key("meta_l-t", 1.0)
        g.expect("terminal: tab 2 opened", "Cmd-T did not open a second tab")
        top_pad = int(g.expect_re(rf"terminal: window {tid} grid \d+ ([1-9]\d+) \d+ \d+ \d+x\d+ in \d+x\d+", "the Terminal window did not make room for a tab bar")[0])
        g.mark = opened
        g.expect(GUI_PROMPT, "the second tab did not start zsh", 60)
        tab_h = top_pad - 6
        top = ty + title_h
        px = g.shot(shots, "terminal-tabs-light")
        left, right, edge = tab_colours(px, tx, top, tw, tab_h)
        if sum(left) < 600 or sum(right) < 600:
            fail(f"the light tab bar is not light: inactive {left}, active {right}")
        passed(f"light mode: Terminal tab bar inactive {left}, active {right} (window at {tx},{ty} {tw} wide, tab bar at y {top}, {tab_h} high)")
        dock = [int(v) for v in g.last(r"desktop: dock at ([\d ]+)").split()]
        g.click(dock[5], dock[-1], 1.0)
        g.expect("desktop: System Settings opened", "System Settings did not open")
        g.expect("settings: panes at ", "System Settings did not draw its panes")
        g.pump(None, 0.8)
        sx, sy, sw, sh2 = (int(v) for v in re.findall(rb"desktop: System Settings opened window \d+ at (-?\d+) (-?\d+) (\d+)x(\d+)", g.out)[-1])
        stop = sy + sh2 - int(re.search(rb"settings: content \d+x(\d+)", g.out[g.out.rindex(b"System Settings opened") :]).group(1))
        panes = [int(v) for v in g.last(r"settings: panes at ([\d ]+)").split()]
        g.click(sx + panes[0], stop + panes[1 + 5])
        g.expect("settings: appearance tiles at ", "the Appearance pane did not draw")
        tiles = [int(v) for v in g.last(r"settings: appearance tiles at ([\d ]+)").split()]
        g.mark = len(g.out)
        g.click(sx + tiles[2], stop + tiles[3], 0.2)
        g.expect("terminal: appearance dark", "the Terminal did not switch to dark while System Settings had the focus", 6)
        passed("the Terminal switched to dark mode live, while System Settings had the focus")
        px = g.shot(shots, "terminal-tabs-dark-behind-settings")
        g.key("meta_l-q", 1.0)
        g.click(tx + tw // 2, ty + title_h // 2, 1.0)
        px = g.shot(shots, "terminal-tabs-dark")
        left, right, edge = tab_colours(px, tx, top, tw, tab_h)
        if max(left) > 80 or max(right) > 110 or sum(right) <= sum(left):
            fail(f"the dark tab bar is not dark: inactive {left}, active {right}")
        passed(f"dark mode: Terminal tab bar inactive {left}, active {right}, bottom line {edge}")
        dock = [int(v) for v in g.last(r"desktop: dock at ([\d ]+)").split()]
        g.mark = len(g.out)
        g.click(dock[0], dock[-1], 1.0)
        wid = g.expect_re(r"files: window (\d+) opened at /root", "clicking the dock did not open Files")[0]
        fx, fy, fw, fh = (int(v) for v in g.last(r"desktop: Files opened window " + wid + r" at (-?\d+) (-?\d+) (\d+)x(\d+)"))
        g.pump(None, 1.5)
        line = g.last(r"files: sidebar ([^\r\n]*)")
        side = [(n, int(x), int(y)) for n, x, y in re.findall(r"([^|@]+)@(\d+),(\d+)", line)]
        names = [n for n, _, _ in side]
        if "Network" not in names or "Bramble" not in names:
            fail(f"Network is not in the Files sidebar: {names}")
        if names.index("Network") < names.index("Bramble"):
            fail(f"Network is not under Locations: {names}")
        passed(f"Files sidebar lists Network under Locations: {' | '.join(names)}")
        nx, ny = next((x, y) for n, x, y in side if n == "Network")
        g.mark = len(g.out)
        g.click(fx + nx, fy + ny, 1.5)
        g.expect("files: at network:", "clicking Network did not open the Network view")
        bar = g.expect_re(r"files: bar ([^\r\n]*) button (\d+) (\d+)", "the Network view has no Connect to Server bar")
        if "SMB and NFS" not in bar[0] and "found on this network" not in bar[0]:
            fail(f"the Network bar says {bar[0]!r}")
        g.pump(None, 1.0)
        g.shot(shots, "files-network")
        passed(f"the Network view shows the bar “{bar[0]}” with a Connect to Server button, and no made-up servers")
        g.mark = len(g.out)
        g.click(fx + int(bar[1]), fy + int(bar[2]), 1.0)
        g.expect("files: connect to server from Network", "the bar button did nothing")
        g.expect("files: sheet connect to server", "the bar button did not open Connect to Server")
        g.shot(shots, "files-network-connect")
        g.key("esc", 1.0)
        g.mark = len(g.out)
        g.key("meta_l-k", 1.0)
        g.expect("files: sheet connect to server", "Cmd-K did not open Connect to Server from Network")
        g.key("esc", 1.0)
        passed("Connect to Server opens from the Network bar and with Cmd-K")
    finally:
        g.close()
        httpd.shutdown()
        shutil.rmtree(tmp, ignore_errors=True)
    print(f"\nscreenshots in {shots}")


def main():
    if len(sys.argv) < 4 or sys.argv[1] not in ("card", "ssh", "gui"):
        sys.exit("usage: appfix-test.py card|ssh|gui WORK QEMU...")
    mode, work, qemu = sys.argv[1], os.path.abspath(sys.argv[2]), sys.argv[3:]
    for need in ("apps/cpath.app", "greet.app", "pathtool.pkg"):
        if not os.path.exists(os.path.join(work, need)):
            fail(f"{work}/{need} is missing")
    {"card": card, "ssh": remote, "gui": gui}[mode](work, qemu)
    print(f"\nPASS ({mode}): " + "; ".join(results))


if __name__ == "__main__":
    main()
