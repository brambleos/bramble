#!/usr/bin/env python3
import hashlib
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

HERE = os.path.dirname(os.path.abspath(__file__))
WIDTH, HEIGHT = 1280, 720
GAP = 0.04
BACKGROUND = b"\x10\x10\x10"
CARD = 256 << 20
START = 2048
STEPS = ["6% memory", "16% storage", "28% usb", "40% network", "50% files", "78% services", "88% launchd", "100% desktop"]


def keep(frame, name):
    if os.environ.get("BRAMBLE_SHOTS") and frame is not None:
        shutil.copy(frame.path, os.path.join(os.environ["BRAMBLE_SHOTS"], f"bootsplash-{name}.ppm"))


def fail(why):
    print(f"\nFAIL: {why}")
    raise SystemExit(1)


def pixels(path):
    data = open(path, "rb").read()
    m = re.match(rb"P6\s+(\d+)\s+(\d+)\s+255\s", data)
    return int(m[1]), int(m[2]), data[m.end():]


class Frame:
    def __init__(self, path, at, serial):
        self.path, self.at, self.serial = path, at, serial
        self.w, self.h, self.body = pixels(path)

    def px(self, x, y):
        i = (y * self.w + x) * 3
        return self.body[i:i + 3]

    def samples(self, step=8):
        return [self.px(x, y) for y in range(0, self.h, step) for x in range(0, self.w, step)]

    def share(self, colour, step=8):
        s = self.samples(step)
        return sum(1 for p in s if p == colour) / len(s)

    def bright(self, rect):
        x, y, w, h = rect
        return max(min(self.px(i, j)) for j in range(y, y + h, 2) for i in range(x, x + w, 2))

    def fill(self, bar):
        x, y, w, h = bar
        return sum(1 for i in range(x, x + w) if min(self.px(i, y + h // 2)) > 200)

    def stray(self, keep):
        out = 0
        for y in range(0, self.h, 4):
            for x in range(0, self.w, 4):
                if any(kx <= x < kx + kw and ky <= y < ky + kh for kx, ky, kw, kh in keep):
                    continue
                if self.px(x, y) != b"\x00\x00\x00":
                    out += 1
        return out

    def text(self):
        return self.share(BACKGROUND) > 0.3

    def text_at_top(self):
        return any(self.px(x, y) not in (BACKGROUND, b"\x00\x00\x00") for y in range(0, 16) for x in range(0, self.w // 2))


class Boot:
    def __init__(self, name, qemu, work, extra=()):
        self.name, self.work = name, os.path.join(work, name)
        os.makedirs(self.work)
        self.sock = os.path.join(self.work, "mon")
        cmd = qemu + list(extra) + self.screen() + ["-monitor", f"unix:{self.sock},server,nowait"]
        self.p = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        self.out = b""
        self.start = time.time()
        self.frames = []
        self.mon = None
        for _ in range(200):
            try:
                m = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
                m.connect(self.sock)
                self.mon = m
                break
            except OSError:
                time.sleep(0.02)
        if self.mon is None:
            fail(f"{name}: no QEMU monitor")

    def screen(self):
        return ["-global", f"bcm2835-fb.xres={WIDTH}", "-global", f"bcm2835-fb.yres={HEIGHT}"]

    def read(self, seconds):
        end = time.time() + seconds
        while True:
            r, _, _ = select.select([self.p.stdout] + ([self.mon] if self.mon else []), [], [], max(0.0, min(0.01, end - time.time())))
            for f in r:
                if f is self.mon:
                    self.mon.recv(65536)
                    continue
                chunk = os.read(self.p.stdout.fileno(), 65536)
                if chunk:
                    self.out += chunk
                    sys.stdout.write(chunk.decode(errors="replace"))
                    sys.stdout.flush()
            if time.time() >= end:
                return

    def seen(self, text):
        return text.encode() in self.out

    def wait(self, text, seconds, why):
        end = time.time() + seconds
        while not self.seen(text):
            if time.time() > end or self.p.poll() is not None:
                fail(f"{self.name}: {why}: did not see {text!r}")
            self.read(0.05)

    def send(self, line):
        self.mon.sendall(line.encode() + b"\n")

    def shot(self):
        path = os.path.join(self.work, f"{len(self.frames):04d}.ppm")
        self.send(f"screendump {path}")
        end = time.time() + 3
        while not (os.path.exists(path) and os.path.getsize(path) >= WIDTH * HEIGHT * 3):
            if time.time() > end:
                return None
            self.read(0.005)
        f = Frame(path, time.time() - self.start, len(self.out))
        self.frames.append(f)
        return f

    def film(self, until, seconds, after=1.0):
        end = time.time() + seconds
        stop = None
        while True:
            self.shot()
            self.read(GAP)
            if stop is None and self.seen(until):
                stop = time.time() + after
            if stop is not None and time.time() > stop:
                return
            if time.time() > end:
                fail(f"{self.name}: did not see {until!r} within {seconds} s")

    def type(self, text):
        self.p.stdin.write(text.encode())
        self.p.stdin.flush()

    def close(self):
        try:
            self.mon.close()
        except OSError:
            pass
        self.p.kill()
        self.p.wait()


def geometry(boot):
    m = re.search(rb"bootsplash: logo at (\d+) (\d+) (\d+)x(\d+), bar at (\d+) (\d+) (\d+)x(\d+)", boot.out)
    if not m:
        fail(f"{boot.name}: the kernel did not say where the logo and bar are")
    v = [int(x) for x in m.groups()]
    return tuple(v[:4]), tuple(v[4:])


def splash_frames(boot, logo, bar):
    handed = boot.out.find(b"bootsplash: 100% desktop")
    out = []
    for f in boot.frames:
        if (handed < 0 or f.serial < handed) and f.bright(logo) > 200 and f.share(b"\x00\x00\x00") > 0.95:
            out.append(f)
    return out


def check_text_console(boot, why):
    f = boot.shot()
    if f is None or not f.text():
        fail(f"{boot.name}: {why}: the screen does not show the text console ({f.share(BACKGROUND) if f else 'no screenshot'})")
    if not f.text_at_top():
        fail(f"{boot.name}: {why}: the text console does not start with the log so far")
    return f


def quiet(qemu, work, results, label):
    b = Boot("quiet", qemu, work)
    try:
        b.film("desktop: the login screen replaced the boot logo", 120, 1.5)
        logo, bar = geometry(b)
        for s in STEPS:
            if not b.seen(f"bootsplash: {s}"):
                fail(f"quiet: the kernel did not reach the boot step {s!r}")
        first = next((i for i, f in enumerate(b.frames) if f.bright(logo) > 200), None)
        if first is None:
            fail("quiet: no screenshot showed the logo")
        shown = splash_frames(b, logo, bar)
        if len(shown) < 3:
            fail(f"quiet: only {len(shown)} screenshots showed the boot screen")
        for f in shown:
            stray = f.stray([logo, (bar[0] - 2, bar[1] - 2, bar[2] + 4, bar[3] + 4)])
            if stray:
                fail(f"quiet: a boot screen at {f.at:.2f} s has {stray} pixels besides the logo and the bar ({f.path})")
            if f.text():
                fail(f"quiet: a boot screen at {f.at:.2f} s shows text ({f.path})")
        fills = [f.fill(bar) for f in shown]
        moves = sorted(set(fills))
        if len(moves) < 2:
            fail(f"quiet: the bar did not move ({fills})")
        if any(b2 < a for a, b2 in zip(fills, fills[1:])):
            fail(f"quiet: the bar went backwards ({fills})")
        texts, blanks, blends = [], [], 0
        for f in b.frames[first:]:
            if f.text():
                texts.append(f)
            dark = f.share(b"\x00\x00\x00") > 0.98 and f.bright(logo) < 40
            if dark:
                blanks.append(f)
            if 120 < f.bright(logo) < 250 and f.share(b"\x00\x00\x00") < 0.5:
                blends += 1
        if texts:
            fail(f"quiet: {len(texts)} screenshots after the logo show the text console ({texts[0].path})")
        if blanks:
            fail(f"quiet: {len(blanks)} screenshots after the logo are blank ({blanks[0].path})")
        if blends == 0:
            fail("quiet: no screenshot caught the fade from the logo to the login screen")
        last = b.frames[-1]
        keep(shown[len(shown) // 2], "boot")
        keep(next(f for f in b.frames[first:] if 120 < f.bright(logo) < 250 and f.share(b"\x00\x00\x00") < 0.5), "fade")
        keep(last, "login")
        if sum(last.px(WIDTH // 2, HEIGHT - 2)) / 3 <= 20 or last.bright(logo) > 200 and last.share(b"\x00\x00\x00") > 0.9:
            fail("quiet: the login screen did not replace the boot screen")
        results.append(f"{label}: {len(b.frames) - first} screenshots from the logo to the login screen: {len(shown)} of the boot screen with no text and the bar at {moves} of {bar[2]} pixels, {blends} mid-fade, no text and no blank frames")
        b.read(0.5)
        b.type("root\r")
        b.wait("Password: ", 20, "the serial console did not ask for a password")
        b.type("root\r")
        b.wait("root@bramble:~# ", 20, "root could not log in on the serial console")
        mark = len(b.out)
        b.type("dmesg; echo dmesg-''done\r")
        b.wait("dmesg-done", 30, "dmesg did not finish")
        dmesg = b.out[mark:].decode(errors="replace")
        boot_log = b.out[:b.out.index(b"bootsplash: 88% launchd")].decode(errors="replace")
        lines = [l.strip() for l in boot_log.replace("\r", "").split("\n") if l.strip() and not l.startswith("qemu-system")]
        missing = [l for l in lines if l not in dmesg]
        if missing:
            fail(f"quiet: {len(missing)} boot lines are missing from dmesg, first {missing[0]!r}")
        results.append(f"{label}: dmesg holds all {len(lines)} boot lines the serial console printed before launchd")
    finally:
        b.close()


def verbose(qemu, work, results, label):
    b = Boot("verbose", qemu, work, ["-append", "verbose"])
    try:
        b.wait("input: ", 60, "the boot did not reach the input devices")
        f = b.shot()
        if f is None or not f.text():
            fail("verbose: the screen does not show the boot messages")
        keep(f, "verbose")
        if b.seen("bootsplash: logo at"):
            fail("verbose: the logo was shown although cmdline.txt says verbose")
        b.wait("desktop: 1280x720", 60, "the desktop did not start after a verbose boot")
        if b.seen("fading from the boot logo"):
            fail("verbose: the desktop faded from a logo that was not shown")
        results.append(f"{label}: verbose on the command line shows the boot messages ({f.share(BACKGROUND):.0%} of the screen is console) and no logo")
    finally:
        b.close()


def key(qemu, work, results, label, name, keyname):
    b = Boot(name, qemu, work)
    try:
        b.wait("bootsplash: 88% launchd", 60, "the boot did not reach launchd")
        b.send(f"sendkey {keyname}")
        b.wait("bootsplash: showing the boot messages: a key was pressed", 10, f"{keyname} did not show the boot messages")
        b.read(0.3)
        keep(check_text_console(b, keyname), name)
        results.append(f"{label}: {keyname} during the boot screen shows the text console with the log so far")
    finally:
        b.close()


def broken(qemu, work, results, label):
    b = Boot("broken", qemu, work)
    try:
        b.wait("bootsplash: 88% launchd", 60, "the boot did not reach launchd")
        start = time.time()
        b.wait("bootsplash: showing the boot messages: the window server is not running", 40, "a window server that cannot start did not bring the text console back")
        b.read(0.3)
        keep(check_text_console(b, "a window server that cannot start"), "broken")
        results.append(f"{label}: a window server that cannot start brings back the text console with the log {time.time() - start:.0f} s after launchd started")
    finally:
        b.close()


def missing(qemu, work, results, label):
    b = Boot("missing", qemu, work)
    try:
        b.wait("bootsplash: showing the boot messages: no window server is installed", 60, "a missing window server did not bring the text console back")
        b.wait("windowserver: no window server is installed; the text console has the screen", 10, "no word that the console has the screen")
        b.read(0.3)
        keep(check_text_console(b, "no window server"), "missing")
        b.wait("bramble login: ", 10, "no login prompt")
        results.append(f"{label}: with no window server installed the text console shows the log and the login prompt")
    finally:
        b.close()


def make_card(path, work, files=()):
    sectors = CARD // 512 - START
    part = os.path.join(work, "card.part")
    with open(part, "wb") as f:
        f.truncate(sectors * 512)
    subprocess.run(["newfs_msdos", "-F", "32", "-v", "BOOTFS", "-S", "512", "-s", str(sectors), os.path.abspath(part)], check=True, capture_output=True)
    mbr = bytearray(512)
    mbr[446:462] = bytes([0, 0, 0, 0, 0x0C, 0, 0, 0]) + struct.pack("<II", START, sectors)
    mbr[510:512] = b"\x55\xaa"
    with open(path, "wb") as f, open(part, "rb") as p:
        f.write(mbr)
        f.write(bytes((START - 1) * 512))
        shutil.copyfileobj(p, f, 1 << 24)
        f.truncate(CARD)
    os.remove(part)
    for source, name in files:
        subprocess.run([sys.executable, "-I", os.path.join(HERE, "fatput.py"), os.path.abspath(path), str(START), os.path.abspath(source), name], check=True, capture_output=True)


def install(qemu, work, results, label, count, packs):
    card = os.path.join(work, "card.img")
    make_card(card, work, [(packs, "bramble-packages.cpio")])
    b = Boot("install", qemu, work, ["-drive", f"if=sd,format=raw,file={os.path.abspath(card)}"])
    try:
        b.film("desktop: the login screen replaced the boot logo", 300, 0.5)
        if not b.seen(f"pkg: installed {count} of {count} packages from the card image"):
            fail("install: the first start did not install the packages in the card image")
        logo, bar = geometry(b)
        shown = splash_frames(b, logo, bar)
        line = (0, bar[1] - 40, WIDTH, 32)
        busy = [f for f in shown if f.stray([logo, (bar[0] - 2, bar[1] - 2, bar[2] + 4, bar[3] + 4)]) > 0]
        if not busy:
            fail("install: no screenshot showed \"Installing packages\" under the logo")
        for f in busy:
            if f.stray([logo, (bar[0] - 2, bar[1] - 2, bar[2] + 4, bar[3] + 4), line]):
                fail(f"install: a boot screen shows something besides the logo, the bar and the status line ({f.path})")
        fills = [f.fill(bar) for f in busy]
        keep(busy[len(busy) // 2], "install")
        results.append(f"{label}: the first start showed \"Installing packages\" in {len(busy)} screenshots with the bar at {sorted(set(fills))} of {bar[2]} pixels")
    finally:
        b.close()


def cpio(out, system, sysapps, daemons, extra=()):
    subprocess.run([sys.executable, "-I", os.path.join(HERE, "mkcpio.py"), out, f"system={system}", f"sysapps={sysapps}", f"daemons={daemons}", *extra], check=True)


def main():
    label, system, sysapps, daemons, loader_at = sys.argv[1:6]
    qemu = sys.argv[6:]
    work = tempfile.mkdtemp(prefix="bramble-bootsplash-")
    full = os.path.join(work, "full.cpio")
    cpio(full, system, sysapps, daemons)
    gone = os.path.join(work, "gone")
    shutil.copytree(system, gone)
    os.remove(os.path.join(gone, "windowserver.app"))
    none = os.path.join(work, "none.cpio")
    cpio(none, gone, sysapps, daemons)
    junk = os.path.join(work, "junk")
    shutil.copytree(system, junk)
    with open(os.path.join(junk, "windowserver.app"), "wb") as f:
        f.write(b"this is not a Bramble app\n" * 64)
    bad = os.path.join(work, "bad.cpio")
    cpio(bad, junk, sysapps, daemons)
    bundle = os.path.join(work, "bundle")
    os.makedirs(bundle)
    count = 8
    seed = open(os.path.join(system, "plutil.app"), "rb").read()
    with open(os.path.join(bundle, "installed"), "w") as f:
        for i in range(count):
            open(os.path.join(bundle, f"demo{i}-1.0.app"), "wb").write(seed)
            f.write(f"demo{i}\t1.0\t{hashlib.sha512(seed).hexdigest()}\n")
    packs = os.path.join(work, "bramble-packages.cpio")
    subprocess.run([sys.executable, "-I", os.path.join(HERE, "mkcpio.py"), packs, f"preinstall={bundle}"], check=True)

    def with_initrd(path):
        return qemu + ["-device", f"loader,file={path},addr={loader_at},force-raw=on"]

    results = []
    quiet(with_initrd(full), work, results, label)
    verbose(with_initrd(full), work, results, label)
    key(with_initrd(bad), work, results, label, "esc", "esc")
    key(with_initrd(bad), work, results, label, "cmdv", "meta_l-v")
    broken(with_initrd(bad), work, results, label)
    missing(with_initrd(none), work, results, label)
    install(with_initrd(full), work, results, label, count, packs)
    print("\n")
    for r in results:
        print(f"PASS {r}")
    shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    main()
