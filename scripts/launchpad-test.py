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
WIDTH, HEIGHT = 1280, 720
TIMEOUT = 1800
FIRST_MS = float(os.environ.get("LAUNCHPAD_FIRST_MS", "150"))
FRAME_MS = float(os.environ.get("LAUNCHPAD_FRAME_MS", "45"))
MEASURE = bool(os.environ.get("LAUNCHPAD_MEASURE"))
NAMES = {" ": "spc", "-": "minus", ".": "dot", "\n": "ret", "/": "slash"}
DEMO = "Launchpad Demo"
RX_FIRST = r"launchpad: first frame ([\d.]+) ms after the toggle"
RX_CLOSING = r"launchpad: first closing frame ([\d.]+) ms after the toggle"
RX_ANIM = r"launchpad: (opened|closed) in (\d+) frames, frame time median ([\d.]+) ms, worst ([\d.]+) ms"


def load(name, file):
    spec = importlib.util.spec_from_file_location(name, os.path.join(HERE, file))
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


pt = load("preinstalltest", "preinstall-test.py")
net, repo = pt.lt.net, pt.lt.repo


class Guest:
    def __init__(self, qemu, tmp, card):
        self.sock = os.path.join(tmp, "monitor")
        self.tmp = tmp
        cmd = qemu + ["-drive", f"if=sd,format=raw,file={card}", "-device", "usb-net,netdev=n0", "-netdev", "user,id=n0",
                      "-global", f"bcm2835-fb.xres={WIDTH}", "-global", f"bcm2835-fb.yres={HEIGHT}", "-monitor", f"unix:{self.sock},server,nowait"]
        self.proc = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        self.out = b""
        self.mark = 0
        self.mon = None
        self.pos = (WIDTH // 2, HEIGHT // 2)
        self.deadline = time.time() + TIMEOUT

    def pump(self, seconds):
        end = min(self.deadline, time.time() + seconds)
        while time.time() < end:
            r, _, _ = select.select([self.proc.stdout], [], [], 0.05)
            if r:
                chunk = os.read(self.proc.stdout.fileno(), 65536)
                if not chunk:
                    return
                self.out += chunk
                sys.stdout.write(chunk.decode(errors="replace"))
                sys.stdout.flush()

    def wait(self, pattern, why, seconds=60, since=None):
        rx = re.compile(pattern.encode())
        end = min(self.deadline, time.time() + seconds)
        while True:
            m = rx.search(self.out, self.mark if since is None else since)
            if m:
                self.mark = max(self.mark, m.end())
                return re.match(pattern, m.group(0).decode(errors="replace"))
            if time.time() > end:
                raise AssertionError(f"{why}: did not see {pattern!r}" + (" (the test ran out of time)" if time.time() >= self.deadline else ""))
            self.pump(0.05)

    def last(self, pattern):
        found = re.findall(pattern.encode(), self.out)
        if not found:
            raise AssertionError(f"no {pattern!r} in the log")
        return found[-1].decode()

    def send(self, line, wait=0.1):
        if self.mon is None:
            for _ in range(50):
                try:
                    self.mon = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
                    self.mon.connect(self.sock)
                    break
                except OSError:
                    time.sleep(0.1)
        self.mon.sendall(line.encode() + b"\n")
        self.pump(wait)

    def type(self, text):
        for c in text:
            self.send(f"sendkey {NAMES.get(c, c)}", 0.06)

    def go(self, x, y, wait=0.3):
        self.send(f"mouse_move {x - self.pos[0]} {y - self.pos[1]}", wait)
        self.pos = (x, y)

    def click(self, x, y, wait=0.5):
        self.go(x, y)
        self.send("mouse_button 1", 0.12)
        self.send("mouse_button 0", wait)

    def serial(self, text):
        self.proc.stdin.write(text.encode())
        self.proc.stdin.flush()

    def sh(self, command, want, why, seconds=120):
        self.serial(command + "\n")
        return self.wait(want, why, seconds)

    def shot(self, name):
        path = os.path.join(self.tmp, name + ".ppm")
        if os.path.exists(path):
            os.remove(path)
        self.send(f"screendump {path}", 0.5)
        for _ in range(100):
            if os.path.exists(path) and os.path.getsize(path) >= WIDTH * HEIGHT * 3:
                break
            self.pump(0.1)
        if not os.path.exists(path):
            raise AssertionError(f"no screenshot for {name}")
        if os.environ.get("BRAMBLE_SHOTS"):
            shutil.copy(path, os.environ["BRAMBLE_SHOTS"])
        data = open(path, "rb").read()
        m = re.match(rb"P6\s+(\d+)\s+(\d+)\s+255\s", data)
        w, body = int(m[1]), data[m.end():]
        return lambda x, y: body[(y * w + x) * 3:(y * w + x) * 3 + 3]

    def close(self):
        if self.proc.poll() is None:
            self.proc.kill()
        self.proc.wait()


def spread(px, cx, cy, half):
    vals = [sum(px(x, y)) / 3 for y in range(cy - half, cy + half, 2) for x in range(cx - half, cx + half, 2)]
    mean = sum(vals) / len(vals)
    return (sum((v - mean) ** 2 for v in vals) / len(vals)) ** 0.5


class Run:
    def __init__(self, g):
        self.g = g
        self.first = []
        self.closing = []
        self.anims = {"opened": [], "closed": []}
        self.notes = []

    def dock(self):
        return [int(v) for v in self.g.last(r"desktop: dock at ([\d ]+)").split()]

    def opened(self, how):
        m = self.g.wait(r"launchpad: (\d+) apps, (\d+) installed, (\d+) with their own icons", f"the Launchpad did not open ({how})")
        counts = (int(m.group(1)), int(m.group(2)), int(m.group(3)))
        t = self.g.wait(r"launchpad: tiles ([^\r\n]*)", "the Launchpad did not list its tiles")
        tiles = {}
        for part in t.group(1).split("; "):
            name, at = part.rsplit("@", 1)
            x, y = at.split(",")
            tiles[name] = (int(x), int(y))
        f = self.g.wait(RX_FIRST, f"no first frame after opening the Launchpad ({how})")
        self.first.append((how, float(f.group(1))))
        if not MEASURE:
            self.anim("opened", how)
        return counts, tiles

    def anim(self, kind, how):
        m = self.g.wait(RX_ANIM.replace("(opened|closed)", f"({kind})"), f"the Launchpad was not {kind} with an animation ({how})")
        n, med, worst = int(m.group(2)), float(m.group(3)), float(m.group(4))
        if n < 3:
            raise AssertionError(f"the Launchpad {kind} in {n} frames ({how}), too few to be seen moving")
        self.anims[kind].append((how, n, med, worst))

    def closed(self, how):
        self.g.wait(r"desktop: Launchpad closed", f"the Launchpad did not close ({how})")
        f = self.g.wait(RX_CLOSING, f"no first frame after closing the Launchpad ({how})")
        self.closing.append((how, float(f.group(1))))
        if not MEASURE:
            self.anim("closed", how)

    def open_from_dock(self, how):
        d = self.dock()
        self.g.click(d[1], d[-1], 0.2)
        return self.opened(how)


def login(g):
    g.wait(r"desktop: \d+x\d+ at scale", "the desktop did not start", 900)
    g.pump(1.5)
    g.type("root\n")
    g.wait(r"desktop: root logged in", "login failed")
    g.wait(r"terminal: tab 1 opened", "no Terminal window after login")
    g.pump(1.0)
    g.send("mouse_move -3000 -3000", 0.3)
    g.pos = (0, 0)
    g.serial("root\n")
    g.pump(0.5)
    g.serial("root\n")
    g.pump(1.0)


def gpu_checks(g):
    bad = re.findall(rb"gpu: sim (?:mismatch|cannot show)[^\r\n]*", g.out)
    if bad:
        raise AssertionError("the simulated display engine differs from the CPU compositor: " + bad[0].decode(errors="replace"))
    if b"composited by the display engine" in g.out:
        return "display engine (GPU=sim)"
    return "CPU compositor"


def demo_package(pack, elf, icon, work):
    out = os.path.join(work, "lpdemo-1.0.app")
    subprocess.run([pack, elf, out, "--name", "lpdemo", "--version", "1.0", "--title", DEMO, "--permissions", "window", "--icon", icon], check=True, capture_output=True)
    return out


def main():
    pre, pack, elf, icon = (os.path.abspath(a) for a in sys.argv[1:5])
    qemu = sys.argv[5:]
    packs = os.path.join(pre, pt.PACKS)
    tmp = tempfile.mkdtemp(prefix="bramble-launchpad-")
    began = time.time()
    httpd = None
    try:
        work = os.path.join(tmp, "work")
        www = os.path.join(tmp, "www")
        os.makedirs(work)
        os.makedirs(www)
        key = os.path.join(work, "test.key")
        subprocess.run([sys.executable, "-I", os.path.join(HERE, "pkgrepo.py"), "keygen", key], check=True, capture_output=True)
        public = repo.public_key(repo.read_key(key)).hex()
        pt.lt.publish(work, www, key, [("lpdemo", "1.0", demo_package(pack, elf, icon, work))], 300)
        httpd = net.serve(www)
        url = f"http://10.0.2.2:{httpd.server_address[1]}/"
        card = os.path.join(tmp, "sd.img")
        files = [(pt.PACKS, packs)] if os.path.isfile(packs) else []
        pt.make_card(card, files)
        g = Guest(qemu, tmp, card)
        r = Run(g)
        try:
            login(g)
            seeded = re.search(rb"pkg: (\d+) packages are read in place from the card", g.out) or re.search(rb"pkg: installed (\d+) of \d+ packages from the card image", g.out)
            if files and not seeded:
                raise AssertionError("the packages on the card were not installed")
            if not MEASURE:
                m = g.wait(r"launchpad: prepared (\d+) apps in ([\d.]+) ms", "the Launchpad was not prepared after login", 120)
                r.notes.append(f"prepared {m.group(1)} apps in the background in {m.group(2)} ms after login")
            (_, installed, own), tiles = r.open_from_dock("first open after login")
            if installed < 4:
                raise AssertionError(f"the Launchpad found only {installed} installed apps")
            g.pump(0.6)
            g.shot("launchpad-first")
            g.send("sendkey esc", 0.3)
            r.closed("Esc")
            g.pump(0.6)
            r.open_from_dock("second open")
            g.pump(0.6)
            g.click(WIDTH // 2, HEIGHT - 150, 0.3)
            r.closed("click on empty space")
            g.pump(0.6)
            r.open_from_dock("third open")
            g.pump(0.5)
            at = g.mark
            g.type("calc\n")
            r.closed("launching Calculator")
            g.wait(r"desktop: Calculator opened window", "typing calc and Enter in the Launchpad did not open Calculator", since=at)
            g.pump(1.0)
            g.send("sendkey meta_l-q", 0.8)
            g.wait(r"desktop: calculator\.app \(process \d+\) ended", "Cmd-Q did not quit Calculator")
            g.wait(r"dhcp: eth0 received an acknowledgement", "no DHCP lease on the simulated USB network", 120, since=0)
            g.sh(f"pkg repo {url} {public}", r"Repository set\.", "pkg repo did not take the test repository")
            g.sh("pkg install lpdemo", r"Installed lpdemo 1\.0", "pkg install lpdemo failed", 300)
            if not MEASURE:
                m = g.wait(r"launchpad: prepared (\d+) apps in ([\d.]+) ms \((\d+) icons made", "the Launchpad was not prepared again after pkg install", 30)
                r.notes.append(f"after pkg install the Launchpad was prepared again in the background in {m.group(2)} ms ({m.group(3)} icon made)")
            g.pump(0.5)
            (_, installed2, own2), tiles2 = r.open_from_dock("after pkg install")
            if DEMO not in tiles2:
                raise AssertionError(f"{DEMO} is not in the Launchpad after pkg install: {sorted(tiles2)}")
            if installed2 != installed + 1 or own2 != own + 1:
                raise AssertionError(f"after pkg install the Launchpad has {installed2} installed apps ({own2} with their own icons), expected {installed + 1} ({own + 1})")
            g.pump(0.8)
            px = g.shot("launchpad-installed")
            x, y = tiles2[DEMO]
            s = spread(px, x, y, 16)
            if s < 8:
                raise AssertionError(f"the {DEMO} tile at {x},{y} shows no icon (spread {s:.1f})")
            r.notes.append(f"{DEMO} appeared with its own icon after pkg install")
            g.send("sendkey esc", 0.3)
            r.closed("Esc after install")
            g.sh("pkg remove lpdemo", r"Removed lpdemo", "pkg remove lpdemo failed", 120)
            if not MEASURE:
                g.wait(r"launchpad: prepared (\d+) apps in", "the Launchpad was not prepared again after pkg remove", 30)
            g.pump(0.5)
            (_, installed3, own3), tiles3 = r.open_from_dock("after pkg remove")
            if DEMO in tiles3 or installed3 != installed or own3 != own:
                raise AssertionError(f"after pkg remove the Launchpad still lists {DEMO} or has {installed3} apps instead of {installed}")
            r.notes.append(f"{DEMO} went away after pkg remove")
            g.pump(0.6)
            g.send("sendkey esc", 0.3)
            r.closed("Esc after remove")
            g.pump(0.5)
            where = gpu_checks(g)
        finally:
            g.close()
        print(f"\nLaunchpad timings on {where} ({installed} installed apps, {own} with their own icons{', packages read from the card' if files else ''}):")
        for how, ms in r.first:
            print(f"  {how}: first frame {ms:.1f} ms after the toggle")
        for how, ms in r.closing:
            print(f"  closed ({how}): first frame {ms:.1f} ms after the toggle")
        for kind, runs in r.anims.items():
            for how, n, med, worst in runs:
                print(f"  {kind} ({how}): {n} frames, median {med:.1f} ms, worst {worst:.1f} ms")
        if MEASURE:
            print(f"\nMEASURED ({time.time() - began:.0f} s)")
            return 0
        slow = [(how, ms) for how, ms in r.first + r.closing if ms > FIRST_MS]
        if slow:
            raise AssertionError(f"the Launchpad took longer than {FIRST_MS:.0f} ms to show its first frame: {slow}")
        heavy = [(kind, how, med) for kind, runs in r.anims.items() for how, _, med, _ in runs if med > FRAME_MS]
        if heavy:
            raise AssertionError(f"the Launchpad animation frames took longer than {FRAME_MS:.0f} ms (median): {heavy}")
        worst_first = max(ms for _, ms in r.first + r.closing)
        print(f"\nPASS ({where}, {time.time() - began:.0f} s): opened {len(r.first)} times and closed {len(r.closing)} times, first frame at most {worst_first:.1f} ms after the toggle (limit {FIRST_MS:.0f} ms), animation frame medians within {FRAME_MS:.0f} ms; closed with Esc, a click on empty space and by launching Calculator; " + "; ".join(r.notes))
        return 0
    except AssertionError as e:
        print(f"\nFAIL: {e}")
        return 1
    finally:
        if httpd:
            httpd.shutdown()
        shutil.rmtree(tmp, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
