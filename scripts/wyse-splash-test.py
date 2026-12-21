#!/usr/bin/env python3
"""The quiet start of the Wyse, judged from pictures of the screen in QEMU.

usage: wyse-splash-test.py TREE [--size WxH] [--only NAME,NAME] [--times N] [--shots DIR]

TREE holds the built Wyse files. The cases `hang` and `panic` need the test
kernel (bramble-wyse-savetest.img). The judgements and the film come from
bootsplash-test.py, the same test for the Pi.
"""
import argparse
import importlib.util
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("bootsplash", os.path.join(HERE, "bootsplash-test.py"))
bs = importlib.util.module_from_spec(spec)
spec.loader.exec_module(bs)
fail = bs.fail
BLACK = b"\x00\x00\x00"
CODE = "/opt/homebrew/share/qemu/edk2-x86_64-code.fd"
VARS = "/opt/homebrew/share/qemu/edk2-i386-vars.fd"
STEPS = ["6% memory", "16% usb", "28% storage", "40% network", "50% files", "78% services", "88% launchd", "100% desktop"]
HANDOFF = "bramble-uefi: handoff"
LOGO = "bootsplash: the logo is on screen"


class Boot(bs.Boot):
    """One start, from the loader's hand-over on; before that the firmware has the screen."""

    def __init__(self, name, qemu, work, extra=()):
        super().__init__(name, qemu, work, extra)
        self.wait(HANDOFF, 90, "the loader did not finish")
        self.entered = time.time()

    def screen(self):
        return []

    def stamp(self, text):
        self.wait(text, 120, "the start did not get there")
        return time.time() - self.entered


class Sticks:
    """A stick for each case: same files, another firmware archive, kernel or cmdline.txt."""

    def __init__(self, tree, work, size):
        self.tree, self.work, self.size = tree, work, size

    def make(self, name, words="", kernel="bramble-wyse.img", extra=(), without=None, broken=False):
        b = os.path.join(self.tree, "build/wyse")
        cpio = os.path.join(b, "bramble-firmware.cpio")
        if extra or without or broken:
            daemons, system = self.dir("daemons"), self.dir("system")
            if broken:
                there = os.path.join(self.work, name + "-system")
                shutil.copytree(system, there)
                with open(os.path.join(there, "windowserver.app"), "wb") as f:
                    f.write(b"this is not a Bramble app\n" * 64)
                system = there
            if without:
                there = os.path.join(self.work, name + "-daemons")
                shutil.copytree(daemons, there)
                os.remove(os.path.join(there, without))
                daemons = there
            cpio = os.path.join(self.work, name + ".cpio")
            self.run("mkcpio.py", cpio, f"apps={self.dir('apps')}", f"system={system}", f"sysapps={self.dir('sysapps')}", f"daemons={daemons}", *extra)
        img = os.path.join(self.work, name + ".img")
        self.run("mkstick.py", img, f"EFI/BOOT/BOOTX64.EFI={self.tree}/uefi/target/uefi/x86_64-unknown-uefi/release/bramble-uefi.efi",
                 f"bramble-wyse.img={b}/{kernel}", f"bramble-firmware.cpio={cpio}", f"bramble-packages.cpio={b}/bramble-packages.cpio",
                 f"bramble-screen={self.text('screen', self.size)}", *([f"cmdline.txt={self.text(name + '-words', words)}"] if words else []))
        return img

    def dir(self, what):
        r = subprocess.run(["make", "-s", "-f", "Makefile", "-f", "-", "BOARD=wyse", "say"], input=f"say:\n\t@echo $(CURDIR)/$({what.upper()}_DIR)\n", cwd=self.tree, text=True, capture_output=True)
        return r.stdout.strip().split("\n")[-1]

    def text(self, name, text):
        p = os.path.join(self.work, name + ".txt")
        with open(p, "w") as f:
            f.write(text + "\n")
        return p

    def run(self, script, *args):
        subprocess.run([sys.executable, "-I", os.path.join(self.tree, "scripts", script), *args], cwd=self.tree, check=True, stdout=subprocess.DEVNULL)


def qemu(stick, work):
    var = os.path.join(work, "vars.fd")
    shutil.copy(VARS, var)
    return ["qemu-system-x86_64", "-machine", "q35", "-cpu", "max", "-m", "2G", "-smp", "4", "-display", "none", "-serial", "stdio", "-no-reboot", "-vga", "std",
            "-global", "VGA.vgamem_mb=32", "-drive", f"if=pflash,format=raw,readonly=on,file={CODE}", "-drive", f"if=pflash,format=raw,file={var}",
            "-device", "qemu-xhci,id=xhci", "-device", "usb-kbd,bus=xhci.0", "-drive", f"if=none,id=stick,format=raw,snapshot=on,file={stick}",
            "-device", "usb-storage,drive=stick,bootindex=0"]


def quiet(stick, work):
    b = Boot("quiet", qemu(stick, work), work)
    try:
        early = []
        while not b.seen(LOGO):
            f = b.shot()
            if f:
                early.append(f)
            if time.time() - b.entered > 60:
                fail("quiet: no logo within 60 s of the hand-over")
        b.film("desktop: the login screen replaced the boot logo", 180, 1.5)
        b.frames = b.frames[len(early):]
        logo, bar = bs.geometry(b)
        for f in early:
            if f.body != early[0].body and f.share(BLACK) < 0.95:
                fail(f"quiet: something besides black and the logo came before the boot picture ({f.path})")
        for s in STEPS:
            if not b.seen(f"bootsplash: {s}"):
                fail(f"quiet: the kernel did not reach the step {s!r}")
        shown = bs.splash_frames(b, logo, bar)
        if len(shown) < 3:
            fail(f"quiet: only {len(shown)} pictures show the boot screen")
        edge = (bar[0] - 2, bar[1] - 2, bar[2] + 4, bar[3] + 4)
        line = (0, bar[1] - 60, bs.WIDTH, 60)
        for f in shown:
            if f.stray([logo, edge, line]):
                fail(f"quiet: a boot screen has more than the logo, the bar and the status line ({f.path})")
        fills = [f.fill(bar) for f in shown]
        if any(n < p for p, n in zip(fills, fills[1:])) or len(set(fills)) < 2:
            fail(f"quiet: the bar has to move, and only forward ({fills})")
        texts = [f for f in b.frames if f.text()]
        blank = [f for f in b.frames if f.share(BLACK) > 0.98 and f.bright(logo) < 40]
        if texts or blank:
            fail(f"quiet: {len(texts)} pictures show text and {len(blank)} are blank ({(texts + blank)[0].path})")
        last = b.frames[-1]
        if last.share(BLACK) > 0.9:
            fail("quiet: the login screen did not replace the boot screen")
        bs.keep(shown[len(shown) // 2], "wyse-boot")
        bs.keep(last, "wyse-login")
        for c in "root":
            b.send(f"sendkey {c}")
            b.read(0.1)
        b.send("sendkey ret")
        b.wait("desktop: root logged in", 20, "the login window did not take the password from the USB keyboard")
        b.type("root\r")
        b.wait("Password: ", 20, "the serial console did not ask for a password")
        b.type("root\r")
        b.wait("root@bramble", 20, "no root shell on the serial console")
        mark = len(b.out)
        b.type("dmesg; echo dmesg-''done\r")
        b.wait("dmesg-done", 60, "dmesg did not finish")
        dmesg = b.out[mark:].decode(errors="replace")
        for want in ("bramble: kernel ", "summary: ", "bootsplash: 100% desktop"):
            if want not in dmesg:
                fail(f"quiet: {want!r} is not in dmesg")
        return f"{len(early)} pictures before the logo (firmware's or black), {len(shown)} of the boot screen, bar {sorted(set(fills))} of {bar[2]}, {len(b.frames)} to the login screen, no text and no blank one, and the USB keyboard logs in"
    finally:
        b.close()


def stays(b, why):
    """The text console has the screen, with the log so far."""
    b.read(1.0)
    f = bs.check_text_console(b, why)
    bs.keep(f, "wyse-" + b.name)
    return f


def words(stick, work, word):
    b = Boot(word, qemu(stick, work), work)
    try:
        b.wait("usb", 60, "no device came up")
        f = b.shot()
        if f is None or not f.text():
            fail(f"{word}: the screen does not show the boot messages")
        b.wait("bramble login:", 120, "no login prompt")
        if b.seen("bootsplash: logo at"):
            fail(f"{word}: the logo was shown")
        if word == "verbose":
            b.wait(f"desktop: {bs.WIDTH}x{bs.HEIGHT}", 120, "the desktop did not start")
            return "the messages are on the screen from the start, no logo, then the desktop"
        b.read(15)
        stays(b, "console")
        b.type("root\r")
        b.wait("Password: ", 20, "no password prompt")
        b.type("root\r")
        b.wait("root@bramble", 20, "no root shell")
        b.type("desktop present\r")
        b.wait("windowserver: the desktop has the screen", 30, "`desktop present` did not give the screen to the desktop")
        return "the text login keeps the screen until `desktop present`"
    finally:
        b.close()


def explained(name, stick, work, line, most, keys=None, until=None):
    b = Boot(name, qemu(stick, work), work)
    try:
        if keys:
            b.wait(until, 90, "the start did not get there")
            # A press before the port's reset is gone with the model's queue, so the
            # key waits for the keyboard, as a hand on a real one would.
            b.wait("0627:0001 keyboard", 60, "the USB keyboard did not come up")
            b.send(f"sendkey {keys}")
        else:
            b.wait(until, 90, "the start did not get there")
        t = time.time()
        b.wait(line, most, "the start did not explain itself")
        took = time.time() - t
        stays(b, name)
        return f"{line!r} on the screen with the log so far, after {took:.1f} s"
    finally:
        b.close()


def times(stick, work, word, n):
    """Seconds from the loader's hand-over to the window server and to the login window."""
    out = []
    for i in range(n):
        b = Boot(f"time-{word or 'quiet'}-{i}", qemu(stick, work), work)
        try:
            ready = re.compile(rb"ready in (\d+) us")
            at = b.stamp(f"desktop: {bs.WIDTH}x{bs.HEIGHT}")
            out.append((int(ready.search(b.out)[1]) / 1e6, at))
        finally:
            b.close()
    kernel, desk = sorted(k for k, _ in out), sorted(d for _, d in out)
    return f"{word or 'quiet'}: ready line {kernel[n // 2]:.2f} s ({kernel[0]:.2f} to {kernel[-1]:.2f}), desktop {desk[n // 2]:.2f} s ({desk[0]:.2f} to {desk[-1]:.2f}), {n} starts"


def main():
    a = argparse.ArgumentParser()
    a.add_argument("tree")
    a.add_argument("--size", default="1920x1200")
    a.add_argument("--only", default="")
    a.add_argument("--times", type=int, default=0)
    a = a.parse_args()
    bs.WIDTH, bs.HEIGHT = (int(v) for v in a.size.split("x"))
    work = tempfile.mkdtemp(prefix="bramble-wyse-splash-")
    s = Sticks(os.path.abspath(a.tree), work, a.size)
    test = "bramble-wyse-savetest.img"
    stop = lambda text: [f"splash-stop={s.text('stop', text)}"]
    cases = {
        "quiet": lambda: quiet(s.make("quiet"), work),
        "verbose": lambda: words(s.make("verbose", "verbose"), work, "verbose"),
        "console": lambda: words(s.make("console", "console"), work, "console"),
        "esc": lambda: explained("esc", s.make("esc", broken=True), work, "bootsplash: showing the boot messages: a key was pressed", 8, "esc", "bootsplash: 88% launchd"),
        "hang": lambda: explained("hang", s.make("hang", kernel=test, extra=stop("hang storage")), work, "bootsplash: showing the boot messages: storage has taken more than 10 s", 25, None, "bootsplash: 28% storage"),
        "panic": lambda: explained("panic", s.make("panic", kernel=test, extra=stop("panic services")), work, "the test asked for a panic at services", 8, None, "bootsplash: 78% services"),
        "broken": lambda: explained("broken", s.make("broken", broken=True), work, "bootsplash: showing the boot messages: the window server is not running", 60, None, "bootsplash: 88% launchd"),
        "noserver": lambda: explained("noserver", s.make("noserver", without="com.bramble.windowserver.plist"), work, "bootsplash: showing the boot messages: no window server is installed", 20, None, "bootsplash: 88% launchd"),
    }
    results = []
    try:
        for name in a.only.split(",") if a.only else cases:
            results.append(f"PASS {name}: {cases[name]()}")
            img = os.path.join(work, name + ".img")
            os.path.exists(img) and os.remove(img)
        if a.times:
            for word in ("", "verbose"):
                results.append("TIME " + times(s.make("time" + word, word), work, word, a.times))
    finally:
        print("\n" + "\n".join(results))
        shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    main()
