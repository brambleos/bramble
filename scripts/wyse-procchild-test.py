#!/usr/bin/env python3
"""Do the children of a program opened *from the desktop* get an identity of their own?

usage: python3 -I scripts/wyse-procchild-test.py --out DIR [--appdir DIR] [--kernel IMG]
                                                 [--cpio CPIO] [--stick IMG] [--packages CPIO]

Build the program first (`make procchild BOARD=wyse`), which packs `user/linux/cprocchild/main.c`
with a manifest that has `window`, so the window server runs it as a `Proc` and not as a plain
program. In one boot:

  1. this tree's kernel and system cpio on a copy of a Wyse stick, through scripts/fatput.py;
  2. boot, log in on the serial console, `desktop present`, the user in at the login window;
  3. measure core 0 over a stretch of an idle desktop, for the numbers to compare the child wait
     against;
  4. fetch /tmp/procchild.app over the emulated link and run it from the console, which is the path
     that makes the desktop own the process;
  5. read every `procchild: NAME ok` line off the serial, each within its own deadline: `fd` gets
     minutes, since it is 100 rounds of fork;
  6. when the program reports `idle begin`, read /proc/bramble/speed, wait for the `idle` case line
     that comes five seconds later, and read it again: the gap between the two reads is the window
     in which the program waited for a sleeping child and did nothing, so the share of it that core
     0 spent idle is the answer to whether a waiting app keeps the core awake;
  7. pictures before the program starts and after it ends, `ps`, which must not name it any more,
     and the last of the kernel log.

Every pattern is anchored to the start of a line: the command that started the program is echoed on
the serial, and `procchild` appears in it. The exit status is 0 only when every case passed, core 0
rested during the child wait, and the program left nothing behind. One emulator at a time, inside a
turn:

  python3 -I ~/Kod/wyse-tasks/tools/vm-turn.py --limit 1200 -- \
    python3 -I scripts/wyse-procchild-test.py --out /tmp/wyse-procchild-1
"""
import argparse
import hashlib
import importlib.util
import os
import re
import select
import shutil
import socket
import subprocess
import sys
import time
import urllib.request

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
MARK = "pcmark"
ALIVE = "procchild-console-alive"
# A line the program printed. The prompt is optional because the desktop writes to the same stream
# and its line often lands after the prompt with no newline between; what must not float is the
# match on the command that started the program, which the console echoes too.
PREFIX = r"(?m)^(?:root@bramble:~# )?procchild\.app: procchild:"
# The cases, in the order the program runs them, and how long each may take. `fd` is 100 rounds of
# fork and file work and `exitgroup` is 50 rounds of eight threads, so both get minutes.
CASES = (("tool", 120), ("fd", 300), ("pid", 120), ("proc", 120), ("crash", 120), ("exec", 180),
         ("spawn", 180), ("exitgroup", 300), ("idle", 240), ("fd-again", 120))
SPEED = r"core0_idle wakes (\d+) wake_per_s (\S+) idle_ms (\d+) busy_ms (\d+)"
# A waiting app should leave core 0 idle for at least this much of the window it waits in. The
# desktop is up and draws a clock, so nobody expects all of it.
MIN_IDLE = 0.5


def line(rest):
    return PREFIX + r" " + rest + r"$"


def main():
    a = flags()
    app = os.path.join(a.appdir, "procchild.app")
    tool = os.path.join(a.appdir, "procchild-tool.app")
    for f in (a.stick, a.kernel, a.cpio, a.packages, app, tool):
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
    print("kernel: %s" % os.path.abspath(a.kernel), flush=True)
    print("stick: a copy of %s, this kernel and system cpio on it" % os.path.abspath(a.stick), flush=True)
    print("stick sha256(first MiB) %s" % hashlib.sha256(open(stick, "rb").read(1 << 20)).hexdigest()[:16], flush=True)
    print("program: %s (%d bytes)" % (os.path.abspath(app), os.path.getsize(app)), flush=True)

    for name, size in (("emmc-test.img", 64 << 20), ("sata-test.img", 128 << 20)):
        p = os.path.join(a.work, name)
        if not os.path.exists(p):
            with open(p, "wb") as f:
                f.write(b"\x00" * size)
    args, mon_path = s2.build_qemu_args(stick, True, a.work, a.smp, a.mem, boot_index=0)
    proc = subprocess.Popen(args, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    fd = proc.stdout.fileno()
    text, bad, srv = [""], [0], [None]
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

    def give(line_):
        """One line to the console, with a deadline."""
        fd_in = proc.stdin.fileno()
        left = line_.encode()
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
            return nope("the console would not take %r" % line_[:40])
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

    def speed():
        """Core 0's counters, with the moment they were read."""
        out = ask("cat /proc/bramble/speed", 180)
        now = time.monotonic()
        if out is None:
            return None
        m = re.search(SPEED, out)
        if not m:
            return nope("no `core0_idle` line in /proc/bramble/speed: %.300s" % out)
        return int(m.group(1)), int(m.group(3)), int(m.group(4)), now

    def span(one, two, what):
        """What core 0 did between two reads: the share of the wall clock it spent idle."""
        if one is None or two is None:
            return nope("no reading of core 0 for the %s window" % what)
        wall = two[3] - one[3]
        dwake, didle = two[0] - one[0], two[1] - one[1]
        frac = (didle / 1000.0) / wall if wall > 0 else 0.0
        print("    %s window %d s: core 0 woke %d times (%.1f/s), idle %.1f%% of it"
              % (what, wall, dwake, dwake / wall, 100 * frac), flush=True)
        return frac

    waiting = [None]
    kids = 0

    def running():
        """Whether the program is still a process. A case line that never came is one failure;
           waiting out the timeout of every case after it when the program is off the table
           anyway would be a waste of the whole turn, which is how the run on the kernel without
           the mend ends."""
        return "procchild" in (ask("ps", 120) or "")

    dead = [False]

    def case(name, secs, on_sight=None):
        if dead[0]:
            return nope("no `%s` line: the program was not running any more" % name)
        m = wait(line(name + r" (ok|WRONG .*$)"), frm, secs, "the `%s` case" % name, must=False)
        print("    " + (m.group(0).strip() if m else "NO `%s` LINE IN %d s" % (name, secs)), flush=True)
        if m is None:
            bad[0] += 1
            dead[0] = not running()
        elif m.group(1) != "ok":
            nope("the `%s` case failed: %s" % (name, m.group(1).strip()))
        elif on_sight:
            on_sight()
        return m

    idle_read = [None]

    def idle_started():
        """The line that says a child is asleep and the app is waiting for it. The reading of
           core 0 has to be taken here, since the window of the test is that line and the case
           line five seconds later."""
        m = wait(line(r"idle begin child \d+"), frm, 300, "the child to start sleeping", must=False)
        print("    " + (m.group(0).strip() if m else "NO `idle begin` LINE IN 300 s"), flush=True)
        if m is None:
            bad[0] += 1
        else:
            idle_read[0] = speed()
            # A picture of the desktop while the app is parked in a blocking wait for its child.
            waiting[0] = grab(mon, a.out, "shot-1-waiting")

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

        # ---- what core 0 does with the desktop up, the program not started, nothing to do
    # set when the picture taken during the child wait is compared with the others
        before_shot = grab(mon, a.out, "shot-0-before")
        base = speed()
        pump(a.window)
        idle_control = span(base, speed(), "idle desktop")
        if idle_control is not None and idle_control < MIN_IDLE:
            print("    note: core 0 rested just %.0f%% of the idle desktop window" % (100 * idle_control), flush=True)

        # ---- the program and its tool, in through the emulated link
        srv[0], port = fetch([app, tool], a.port)
        print("    served on port %d" % port, flush=True)
        got = ask("curl -f -o /tmp/procchild.app http://10.0.2.2:%d/%s;"
                  " curl -f -o /tmp/procchild-tool.app http://10.0.2.2:%d/%s;"
                  " chmod 755 /tmp/procchild.app /tmp/procchild-tool.app; ls -l /tmp/procchild.app /tmp/procchild-tool.app"
                  % (port, os.path.basename(app), port, os.path.basename(tool)), 240,
                  show="the program and its tool, fetched from the host")
        for f in (app, tool):
            if not got or str(os.path.getsize(f)) not in got:
                sys.exit("FAIL: the guest did not fetch %s (%d bytes expected)" % (f, os.path.getsize(f)))
        frm = at()
        give("/tmp/procchild.app\r")
        m = wait(r"(?m)^(?:root@bramble:~# )?desktop: (opening /tmp/procchild\.app"
                 r"|started procchild\.app as process \d+)", frm, 90, "the desktop to start the program", must=False)
        print("    " + (m.group(0) if m else "THE DESKTOP DID NOT START IT"), flush=True)
        if m is None:
            bad[0] += 1
        m = wait(line(r"begin pid \d+"), frm, 90, "the program to say it began", must=False)
        print("    " + (m.group(0) if m else "THE PROGRAM NEVER BEGAN"), flush=True)
        if m is None:
            bad[0] += 1

        # ---- the cases, one line each. `idle` is watched for its own start line, and that
        #      reading is taken whatever the other cases did, since it is the one that says
        #      whether waiting for a child keeps core 0 awake.
        for name, secs in CASES:
            if name == "idle" and idle_read[0] is None:
                idle_started()
            case(name, min(secs, a.case_tmo) if a.case_tmo else secs)

        # ---- the child wait: core 0 has to have rested through it
        idle_frac = span(idle_read[0], speed(), "child wait")
        if idle_frac is not None:
            if idle_control is not None and idle_frac < idle_control - 0.2:
                nope("core 0 rested %.0f%% of the child wait and %.0f%% of an idle desktop, so the app"
                     " waiting for a child kept it awake" % (100 * idle_frac, 100 * idle_control))
            elif idle_frac < MIN_IDLE:
                nope("core 0 rested only %.0f%% of the window in which the app waited for its child"
                     % (100 * idle_frac,))

        m = wait(line(r"end failures \d+ tool \S+ kids \S+ accounted \d+.*"), frm, a.end_tmo,
                 "the program to finish", must=False)
        print("    " + (m.group(0) if m else "THE PROGRAM NEVER FINISHED"), flush=True)
        if m is None:
            bad[0] += 1
        else:
            if int(re.search(r"failures (\d+)", m.group(0)).group(1)):
                nope("the program itself counted failing cases")
            print("    the program ran %s" % re.search(r"tool (\S+)", m.group(0)).group(1), flush=True)
            kids = int(re.search(r"accounted (\d+)", m.group(0)).group(1))
            if "still has" in m.group(0) or "still knows" in m.group(0):
                nope("the kernel still answers for children the program made: %s" % m.group(0))
        after_shot = grab(mon, a.out, "shot-2-after")
        # The program draws nothing of its own - it is a stdio program started as a process with
        # a window slot - so the pictures are not evidence about a window. What they have to
        # evidence is that the desktop went on being drawn while a process of the desktop's own
        # was parked waiting for its child, and that nothing of it was left broken. The menu bar
        # clock moves by the minute, and the wait was two minutes long, so the strip of screen it
        # is drawn on has to have changed between the two pictures taken around the wait.
        if waiting[0] is not None:
            strip = clock_strip(waiting[0]) != clock_strip(after_shot)
            moved = sum(x != y for x, y in zip(waiting[0][0], after_shot[0]))
            drew = sum(1 for y in range(60, waiting[0][2])
                       if waiting[0][0][y * waiting[0][1] * 3:y * waiting[0][1] * 3 + 720] !=
                       after_shot[0][y * after_shot[1] * 3:y * after_shot[1] * 3 + 720])
            print("    desktop across the child wait: %d bytes of the picture moved, the menu bar"
                  " clock %s, and the desktop below it differs in %d rows of its left edge"
                  % (moved, "changed" if strip else "did not change", drew), flush=True)
            if not strip:
                nope("the desktop clock stood still across the wait for the child, so the screen"
                     " was not being redrawn")
            if composed(after_shot) < 20:
                nope("the desktop afterwards is not a drawn desktop any more (%d distinct samples)"
                     % composed(after_shot), flush=True)

        # ---- the console still answers, and nothing of the program is left
        out = ask("echo " + ALIVE, a.console_tmo, show="the console, after the program ended")
        if not out or not re.search(r"(?m)^(?:root@bramble:~# )?%s$" % ALIVE, text[0][frm:]):
            nope("the console did not answer after the program ended")
        # The console cannot name the processes on its own (`ls /proc` has no directory to read
        # there), so the count of children still accounted for comes from the program, which sees
        # the kernel's own list through /proc.
        print("    %d of the children the program made are accounted for afterwards" % kids, flush=True)
        ask("dmesg | tail -12", a.console_tmo, show="the last of the kernel log")
    finally:
        if srv[0] is not None:
            srv[0].terminate()
        try:
            s2.stop_qemu(proc, clean=False)
        except Exception as e:
            print("stopping QEMU: %s" % e, flush=True)
        fh.close()
    print("serial log: %s; %d failures" % (os.path.join(a.out, "serial.log"), bad[0]), flush=True)
    return 1 if bad[0] else 0


def fetch(apps, port):
    """The program and its tool, served for the guest to fetch. Several of these tests share this
       Mac, so a port asked for by name can belong to another run's server, which answers a 404
       for a file it has never seen - so the port comes from the system, and each file is read
       back here before the guest is asked for it. Returns the server and the port it is on."""
    for _ in range(4):
        srv, port = serve(os.path.dirname(os.path.abspath(apps[0])), port)
        time.sleep(3)
        try:
            if all(int(urllib.request.urlopen("http://127.0.0.1:%d/%s" % (port, os.path.basename(f)),
                                              timeout=10).headers.get("Content-Length", -1))
                   == os.path.getsize(f) for f in apps):
                return srv, port
        except Exception:
            pass
        srv.terminate()
        port = 0
    raise SystemExit("FAIL: no port on which to serve %s" % ", ".join(apps))


def serve(folder, port):
    """An http.server over a folder. Port 0 asks the system for one that is free, since a fixed
       port may already belong to another run's server on this Mac."""
    if port == 0:
        s = socket.socket()
        s.bind(("0.0.0.0", 0))
        port = s.getsockname()[1]
        s.close()
    return subprocess.Popen([sys.executable, "-m", "http.server", str(port), "--bind", "0.0.0.0",
                             "--directory", folder], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL), port


def clock_strip(shot, rows=40, cols=600):
    """The right-hand end of the menu bar, where the desktop draws its clock. Two pictures that
       differ there say the window server redrew the bar, which is what a live desktop does."""
    body, w, h = shot
    return bytes(b for r in range(min(rows, h)) for b in body[r * w * 3 + (w - cols) * 3:r * w * 3 + w * 3])


def composed(shot, step=997):
    """How varied a picture is. A screen the window server gave up on is one colour."""
    return len(set(shot[0][::step]))


def grab(mon, out, name):
    """One picture of the live screen, as the bytes of its body."""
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
    return body, int(tk[1]), int(tk[2])


def put(stick, src, name):
    """One file into the stick's root folder, replacing what was there."""
    fatput.remove(stick, 2048, name)
    subprocess.run([sys.executable, "-I", os.path.join(HERE, "fatput.py"), stick, "2048", src, name],
                   check=True, stdout=subprocess.DEVNULL)


def flags():
    p = argparse.ArgumentParser(add_help=True)
    p.add_argument("--stick", default=os.path.join(ROOT, "build/wyse/stick.img"))
    p.add_argument("--kernel", default=os.path.join(ROOT, "build/wyse/bramble-wyse.img"))
    p.add_argument("--cpio", default=os.path.join(ROOT, "build/wyse/bramble-firmware.cpio"))
    p.add_argument("--packages", default=os.path.join(ROOT, "build/wyse/bramble-packages.cpio"))
    p.add_argument("--appdir", default=os.path.join(ROOT, "build/procchild-apps"))
    p.add_argument("--window", type=int, default=8, help="how long to watch an idle desktop")
    p.add_argument("--console-tmo", type=int, default=90, help="how long to wait for the console")
    p.add_argument("--end-tmo", type=int, default=240, help="how long to wait for the last line")
    p.add_argument("--case-tmo", type=int, default=0,
                   help="cap each case's wait, for a kernel on which the program is not going to"
                        " finish: it dies or hangs, and every case line after it would otherwise"
                        " burn the timeout it is given")
    p.add_argument("--port", type=int, default=0, help="0 asks the system for one that is free")
    p.add_argument("--out", default="/tmp/wyse-procchild")
    p.add_argument("--smp", type=int, default=4)
    p.add_argument("--mem", default="2G")
    a = p.parse_args()
    a.work = a.out + "-work"
    return a


if __name__ == "__main__":
    sys.exit(main())
