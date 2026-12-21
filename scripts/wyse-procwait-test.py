#!/usr/bin/env python3
"""Does a program opened from the desktop give the core back while it waits?

usage: python3 -I scripts/wyse-procwait-test.py --out DIR [--appdir DIR] [--kernel IMG]
                                                [--cpio CPIO] [--stick IMG] [--packages CPIO]
                                                [--first N] [--apart N]

Build the program first (`make procwait BOARD=wyse`), which packs `user/linux/cprocwait/main.c` with
a manifest that has `window`, so the window server runs it as a `Proc`. In one boot:

  1. this tree's kernel and system cpio on a copy of a Wyse stick, through scripts/fatput.py;
  2. boot, log in on the serial console, `desktop present`, the user in at the login window;
  3. fetch /tmp/procwait.app over the emulated link and start it from the console, which is the
     path that makes the desktop own the process;
  4. while it sits in `epoll_wait` with nothing ready - the `hold` case, 90 s - take a picture, ask
     the console for `echo procwait-console-alive`, wait, and take another picture at least --apart
     seconds after the first. The console must answer and the clock in the menu bar must have
     moved, which is what a desktop that is being starved of its core does not do;
  5. read back every `procwait: NAME ok` line, and the `end failures N` line.

Every pattern is anchored to the start of a line: the command that started the program is echoed on
the serial, and `procwait` appears in it. The exit status is 0 only when the desktop stayed alive
and every case passed. Run it inside a turn, one emulator at a time:

  python3 -I ~/Kod/wyse-tasks/tools/vm-turn.py --limit 1200 -- \
    python3 -I scripts/wyse-procwait-test.py --out /tmp/wyse-procwait-1
"""
import argparse
import hashlib
import importlib.util
import os
import re
import select
import shutil
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)


def load(name, file):
    spec = importlib.util.spec_from_file_location(name, os.path.join(HERE, file))
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


s2 = load("s2", "wyse-stage2-test.py")
fatput = load("fatput", "fatput.py")

PROMPT = r"root@bramble:[^\n]*# "
MARK = "pwmark"
# The window server names a Wayland client after the bridge that served it, unless the app had a
# manifest to name it, which is the whole point of the app route.
FF_WINDOW = r"(?m)^desktop: (Wayland|[Ff]irefox).{0,60}opened window"
STARTED = r"desktop: opening \S*firefox|desktop: started firefox\.app as process \d+|launchd: spawned \[firefox\]"


def main():
    a = flags()
    for f in (a.stick, a.kernel, a.cpio, a.packages, os.path.join(a.appdir, "procwait.app")):
        if not os.path.exists(f):
            sys.exit("no such file: " + f)
    os.makedirs(a.work, exist_ok=True)
    os.makedirs(a.out, exist_ok=True)
    stick = os.path.join(a.work, "stick.img")
    if os.path.exists(stick):
        os.remove(stick)
    subprocess.run(["cp", "-c", a.stick, stick], check=True)
    for src, name in ((a.kernel, "bramble-wyse.img"), (a.cpio, "bramble-firmware.cpio"),
                      (a.packages, "bramble-packages.cpio")):
        put(stick, src, name)
    with open(os.path.join(a.work, "cmdline.txt"), "w") as f:
        f.write("console\n")
    put(stick, os.path.join(a.work, "cmdline.txt"), "cmdline.txt")
    shutil.copyfile(s2.OVMF_VARS, os.path.join(a.work, "ovmf-vars-0.fd"))
    print("stick: a copy of %s, this tree's kernel and system cpio on it" % os.path.abspath(a.stick), flush=True)
    print("stick sha256(first MiB) %s" % hashlib.sha256(open(stick, "rb").read(1 << 20)).hexdigest()[:16], flush=True)
    print("program: %s (%d bytes)" % (os.path.abspath(os.path.join(a.appdir, "procwait.app")),
                         os.path.getsize(os.path.join(a.appdir, "procwait.app"))), flush=True)

    for name, size in (("emmc-test.img", 64 << 20), ("sata-test.img", 128 << 20)):
        p = os.path.join(a.work, name)
        if not os.path.exists(p):
            with open(p, "wb") as f:
                f.write(b"\x00" * size)
    args, mon_path = s2.build_qemu_args(stick, True, a.work, a.smp, a.mem, boot_index=0)
    proc = subprocess.Popen(args, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    fd = proc.stdout.fileno()
    text, bad = [""], [0]
    fh = open(os.path.join(a.out, "serial.log"), "wb")

    def pump(secs):
        stop = time.monotonic() + secs
        while time.monotonic() < stop:
            if select.select([fd], [], [], 0.05)[0]:
                got = os.read(fd, 65536)
                if not got:
                    raise SystemExit("FAIL: QEMU ended:\n" + text[0][-800:])
                s = s2.strip_ansi(got.decode("utf-8", "replace")).replace("\r", "")
                text[0] += s
                fh.write(s.encode())
                fh.flush()

    def at():
        return len(text[0])

    def wait(rx, frm, secs, why, must=True):
        stop = time.monotonic() + secs
        while time.monotonic() < stop:
            m = re.search(rx, text[0][frm:])
            if m:
                return m
            pump(0.2)
            if proc.poll() is not None:
                break
        if must:
            sys.exit("FAIL: nothing matched %r (%s) in %d s; tail:\n%s" % (rx, why, secs, text[0][-700:]))
        return None

    def nope(why):
        bad[0] += 1
        print("FAIL " + why, flush=True)
        return None

    def give(line):
        """One line to the console, with a deadline."""
        fd_in = proc.stdin.fileno()
        left = line.encode()
        stop = time.monotonic() + 40
        while left and time.monotonic() < stop:
            if not select.select([], [fd_in], [], 0.2)[1]:
                continue
            try:
                n = os.write(fd_in, left)
            except BlockingIOError:
                continue
            left = left[max(n, 1):]
        if left:
            return nope("the console would not take %r" % line[:40])
        return True

    def ask(cmd, secs=240, show=None):
        """One line on the console, and what came back before the marker."""
        frm = at()
        if not give(cmd + "; echo %s-$?\r" % MARK):
            return None
        m = wait(r"(?m)^%s-(\d+)" % MARK, frm, secs, "the console to answer", must=False)
        if m is None:
            return nope("%s: the console did not answer in %d s" % (cmd[:50], secs))
        out = text[0][frm:frm + m.start()]
        out = re.sub(r"(?m)^.*%s-\d+$" % MARK, "", out)
        out = out.split("\n", 1)[-1] if out.startswith(cmd) else out
        if show:
            print("--- %s\n%s" % (show, out.strip()[:12000]), flush=True)
        return out

    srv = None
    try:
        # ---- the console
        wait("bramble login: ", 0, 480, "the login prompt")
        pump(4)
        m = re.search(r"(\d) of (\d) cores online, (\d) run apps", text[0])
        print("boot: " + (m.group(0) if m else "no core line"), flush=True)
        os.write(proc.stdin.fileno(), b"root\r")
        wait(r"(?i)password", at() - 4, 60, "the password prompt")
        pump(2)
        os.write(proc.stdin.fileno(), b"root\r")
        wait(PROMPT, at() - 4, 120, "the shell prompt")
        if "uid=0(root)" not in (ask("id", 120) or ""):
            nope("the console ran no command")

        # ---- the desktop, and the user in it
        os.write(proc.stdin.fileno(), b"desktop present\r")
        wait(r"windowserver: the desktop has the screen", at() - 16, 120, "the window server to take the screen")
        m = wait(r"desktop: \d+x\d+ at scale [0-9.]+, ready in \d+ ms", at() - 40, 240, "the desktop to come up")
        print("desktop: " + m.group(0), flush=True)
        mon = s2.monitor_connect(mon_path)
        if mon is None:
            nope("no monitor socket")
        for _ in range(4):
            time.sleep(5)
            if mon is not None:
                s2.send_usb(mon, "root\n")
            if wait(r"wayland: listening on", at() - 22, 25, "", must=False):
                break
        else:
            nope("the desktop login never took")
        pump(8)
        if mon is None:
            nope("no monitor, so no keystrokes")

        # ---- the app under test, in through the package tool
        packs = ask("ls /Packages", 120).replace("\n", " ").strip()
        print("what is installed: %s" % packs[:300], flush=True)
        srv = serve(os.path.abspath(a.appdir), a.port)
        time.sleep(4)
        ask("curl -f -o /tmp/procwait.app http://10.0.2.2:%d/procwait.app; chmod 755 /tmp/procwait.app;"
            " ls -l /tmp/procwait.app" % a.port, 240, show="the program, fetched from the host")

        # ---- start it, and watch the desktop while it waits in epoll_wait with nothing ready.
        # Every pattern here is anchored to the start of a line, because the echo of the command
        # that started this program is on the serial too, and a pattern that floats matches it.
        frm = at()
        give("/tmp/procwait.app\r")
        m = wait(r"(?m)^(?:root@bramble:~# )?desktop: (opening /tmp/procwait\.app"
                 r"|started procwait\.app as process \d+)",
                 frm, 90, "the desktop to start the program", must=False)
        print("    " + (m.group(0) if m else "THE DESKTOP DID NOT START IT"), flush=True)
        if m is None:
            bad[0] += 1
        m = wait(line(r"begin pid \d+"), frm, 90, "the program to say it began", must=False)
        print("    " + (m.group(0) if m else "THE PROGRAM NEVER BEGAN"), flush=True)
        if m is None:
            bad[0] += 1

        own = lambda frm: [l for l in text[0][frm:].splitlines() if "procwait: " in l]
        zero = grab(mon, a.out, "shot-0-before")
        time.sleep(a.first)
        one = grab(mon, a.out, "shot-1-clock")
        out = ask("echo " + ALIVE, a.console_tmo, show="the console, while the program waits in epoll_wait")
        answered = out is not None and re.search(r"(?m)^(?:root@bramble:~# )?%s$" % ALIVE, text[0][frm:]) is not None
        print("    the console %s while the program waited" % ("ANSWERED" if answered else "NEVER ANSWERED"), flush=True)
        if not answered:
            bad[0] += 1

        while time.monotonic() - one[1] < a.apart:
            pump(2)
        two_shot = grab(mon, a.out, "shot-2-clock")
        gap = int(two_shot[1] - one[1])
        c1, c2 = crop_clock(one, a.clock_rows, a.clock_cols), crop_clock(two_shot, a.clock_rows, a.clock_cols)
        moved = sum(x != y for x, y in zip(c1, c2))
        print("    menu bar clock: %d bytes different over %d s" % (moved, gap), flush=True)
        if moved < 200:
            bad[0] += 1
            print("    FAIL the clock did not move, so the desktop was not drawing", flush=True)
        whole = sum(x != y for x, y in zip(zero[0], two_shot[0])) if len(zero[0]) == len(two_shot[0]) else -1
        print("    whole screen: %s bytes different over %d s"
              % ("%d" % whole if whole >= 0 else "the sizes differ", gap), flush=True)

        m = wait(line(r"end failures \d+"), frm, a.end_tmo, "the program to finish", must=False)
        print("    " + (m.group(0) if m else "THE PROGRAM NEVER FINISHED"), flush=True)
        if m is None:
            bad[0] += 1
        three = grab(mon, a.out, "shot-3-after")
        print("\n".join(own(frm)), flush=True)
        for want in ("a", "hold", "b", "c", "d-ppoll", "d-pselect", "e", "f"):
            if not re.search(line(want + " ok"), text[0][frm:]):
                nope("no `procwait: %s ok` line" % want)
        m = re.search(line(r"end failures (\d+)"), text[0][frm:])
        if m and m.group(1) != "0":
            nope("the program itself counted %s failing cases" % m.group(1))
    finally:
        if srv is not None:
            srv.terminate()
        try:
            s2.stop_qemu(proc, clean=False)
        except Exception as e:
            print("stopping QEMU: %s" % e, flush=True)
        fh.close()
    print("serial log: %s; %d failures" % (os.path.join(a.out, "serial.log"), bad[0]), flush=True)
    return 1 if bad[0] else 0


ALIVE = "procwait-console-alive"
# A line the desktop or the program printed. The prompt is optional because the desktop writes to
# the same stream and its line often lands after the prompt without a newline between; what must not
# float is the match on the command that started this program, which is echoed too.
PREFIX = r"(?m)^(?:root@bramble:~# )?procwait\.app: procwait:"


def line(rest):
    return PREFIX + r" " + rest + r"$"


def crop_clock(shot, rows, cols):
    """The right-hand end of the menu bar, where the clock is drawn."""
    body, w, h = shot[0], shot[2], shot[3]
    out = bytearray()
    for r in range(min(rows, h)):
        row = body[r * w * 3:(r + 1) * w * 3]
        out += row[-cols * 3:]
    return bytes(out)


def grab(mon, out, name):
    """One picture, its width, and when it was taken. Nothing stops, so this is the live screen."""
    ppm = os.path.join(out, name + ".ppm")
    if os.path.exists(ppm):
        os.remove(ppm)
    s2.monitor_send(mon, "screendump " + ppm)
    end = time.monotonic() + 12
    while time.monotonic() < end and not os.path.exists(ppm):
        time.sleep(0.2)
    if not os.path.exists(ppm):
        raise SystemExit("FAIL no picture from the emulator")
    raw = open(ppm, "rb").read()
    subprocess.run(["sips", "-s", "format", "png", ppm, "--out", os.path.join(out, name + ".png")],
                   check=False, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    os.remove(ppm)
    head, body = raw.split(b"255\n", 1)
    tk = head.split()
    if tk[0] != b"P6" or len(tk) < 3:
        raise SystemExit("FAIL: %s is not a plain PPM picture" % name)
    return body, time.monotonic(), int(tk[1]), int(tk[2])


def serve(folder, port):
    """The app bundle, for the guest to fetch over the emulated link."""
    return subprocess.Popen([sys.executable, "-m", "http.server", str(port), "--bind", "0.0.0.0",
                             "--directory", folder], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


def put(stick, src, name):
    """One file into the stick's root folder, replacing what was there."""
    fatput.remove(stick, 2048, name)
    subprocess.run([sys.executable, "-I", os.path.join(HERE, "fatput.py"), stick, "2048", src, name],
                   check=True, stdout=subprocess.DEVNULL)


def dump(mon, path):
    """stop, screendump, cont, keep the picture as a PNG."""
    ppm = path + ".ppm"
    if os.path.exists(ppm):
        os.remove(ppm)
    if mon is None:
        return None
    s2.monitor_send(mon, "stop")
    time.sleep(0.6)
    s2.monitor_send(mon, "screendump " + ppm)
    end = time.monotonic() + 8
    while time.monotonic() < end and not os.path.exists(ppm):
        time.sleep(0.2)
    s2.monitor_send(mon, "cont")
    time.sleep(0.6)
    if not os.path.exists(ppm):
        return None
    subprocess.run(["sips", "-s", "format", "png", ppm, "--out", path], check=False,
                   stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    os.remove(ppm)
    return path


def flags():
    p = argparse.ArgumentParser(add_help=True)
    p.add_argument("--stick", default="/tmp/n-firefox/build/wyse/ff-stick-text.img")
    p.add_argument("--kernel", default=os.path.join(ROOT, "build/wyse/bramble-wyse.img"))
    p.add_argument("--cpio", default=os.path.join(ROOT, "build/wyse/bramble-firmware.cpio"))
    p.add_argument("--packages", default="/tmp/nffwin-repo-packages.cpio")
    p.add_argument("--appdir", default=os.path.join(ROOT, "build/procwait-apps"))
    p.add_argument("--first", type=int, default=10, help="how long into the wait the first picture is taken")
    p.add_argument("--apart", type=int, default=70, help="seconds between the two pictures of the clock")
    p.add_argument("--clock-rows", type=int, default=40, help="how much of the top of the screen the menu bar is")
    p.add_argument("--clock-cols", type=int, default=560, help="how much of the right of the menu bar the clock is")
    p.add_argument("--console-tmo", type=int, default=60, help="how long to wait for the console to answer")
    p.add_argument("--end-tmo", type=int, default=240, help="how long to wait for the last line")
    p.add_argument("--repo", default="")
    p.add_argument("--port", type=int, default=8097)
    p.add_argument("--work", default="/tmp/wyse-procwait")
    p.add_argument("--out", default="/tmp/wyse-procwait")
    p.add_argument("--smp", type=int, default=4)
    p.add_argument("--mem", default="2G")
    p.add_argument("--no-install", action="store_true", help="press the tile of the app the stick already has")
    a = p.parse_args()
    a.work = a.out + "-work"
    return a


if __name__ == "__main__":
    sys.exit(main())
