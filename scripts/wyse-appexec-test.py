#!/usr/bin/env python3
"""Do the forked children of a program opened *from the desktop* get the execve the kernel gives
the shell's own children?

usage: python3 -I scripts/wyse-appexec-test.py --out DIR [--kernel IMG] [--cpio CPIO]
                                                 [--stick IMG] [--packages CPIO] [--appdir DIR]

`make appexec appexec-tool BOARD=wyse` packs user/linux/appexec/main.c twice: as `appexec.app`
(with `window`, so the window server runs it as a `Proc`) and as `appexec-tool.app` (without, so
a process may exec it). In one boot:

  1. the kernel on a copy of a Wyse stick, through scripts/fatput.py;
  2. boot, log in on the serial console, `desktop present`, the user in at the login window;
  3. fetch both packs over the emulated link;
  4. run `/tmp/appexec.app` from the console, which is the path that makes the desktop own the
     process, and read every `appexec: NAME ...` line off the serial: the probe table (what the
     kernel answers for /bin/NAME and /usr/bin/NAME), then the twelve cases, then `END`;
  5. run `/tmp/appexec-tool.app` from the console - a child of the built-in shell, the forked
     child of the shell the desktop program's children are compared against - and read the same
     lines again, so the two answers sit next to each other;
  6. pictures around each run, `ps`, which must not name either one any more, and the last of
     the kernel log.

A case line is `appexec: NAME ok [note]` or `appexec: NAME WRONG reason`. A refusal that the
program's own limits make correct (no shell inside the windowed program's view, an interpreter
outside it) is ok with the reason; WRONG is a hang, a wrong errno, or a privilege the child
should not have. The exit status is 0 only when every case of both runs is ok. One emulator at a
time, inside a turn:

  python3 -I ~/Kod/wyse-tasks/tools/vm-turn.py --limit 1800 -- \
    python3 -I scripts/wyse-appexec-test.py --out /tmp/wyse-appexec-1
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
MARK = "apmark"
ALIVE = "appexec-console-alive"
# A line the program printed. The prefix is optional because a windowed program's output is
# labelled `appexec.app:` by the desktop, and a plain child of the shell prints nothing but its
# own line; the match must not be on the command that started the program, which the console
# echoes too.
# No ^ anchor: a console prompt redraw glues the app's next line onto the prompt line
# (after a \x1b[?2004h), and the wait has to find "appexec: ..." in the middle of such a line.
PREFIX = r"(?m)(?:[^\s:]+\.app: )?appexec:"
PROBES = ["/bin/%s" % n for n in ("sh", "zsh", "ls", "cat", "cp", "mv", "rm", "mkdir", "rmdir",
                                  "touch", "echo", "printf", "test", "true", "false", "sleep",
                                  "head", "tail", "sort", "uniq", "wc", "cut", "tr", "sed",
                                  "grep", "find", "xargs", "dirname", "basename", "date",
                                  "uname", "env", "id")]
# The cases, in the order the program prints them (the wait for each starts after the previous
# one was consumed, so a line from one run is never re-read by the other): the probes, then
# system and popen, then the `#!` and limits cases, and the windowed-target case last. The
# shell column says the windowed-target case is skipped there, and the line still comes
# through as `ok`. A child that becomes the built-in shell reads an argumentless prompt from
# its own fd 0, which the program opens as /dev/null (see main.c), so a system or popen ask
# ends at once and the column never stops in it.
CASES = (("system_exit3", 90), ("popen_echo", 90),
         ("shebang_sh", 90), ("shebang_linearg", 90), ("shebang_of_shebang", 90),
         ("shebang_loop", 120), ("no_x_bit", 90), ("cwd_relative", 90), ("shebang_args", 90),
         ("interp_missing", 90), ("spawnp_zsh", 90), ("fd_cloexec", 90), ("suid_script", 120),
         ("jail_exterior", 90), ("child_limits", 90), ("script_widens", 90),
         ("windowed_target", 120))


def line(rest):
    # (?m): a wait can match a line in the middle of the buffer, not only the last one - the
    # probe block lands in one burst, and without it every probe wait would time out.
    return r"(?m)" + PREFIX + r" " + rest + r"$"


def main():
    a = flags()
    app = os.path.join(a.appdir, "appexec.app")
    child = os.path.join(a.appdir, "appexec-child.app")
    tool = os.path.join(a.appdir, "appexec-tool.app")
    empty = os.path.join(a.appdir, "appexec-empty.app")
    for f in (a.stick, a.kernel, a.cpio, a.packages, app, child, tool, empty):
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
    print("programs: %s, %s, %s and %s" % (os.path.abspath(app), os.path.abspath(child),
                                            os.path.abspath(tool), os.path.abspath(empty)), flush=True)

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
        if why and not why.startswith("the probe"):
            return None
        # The probe line should be there; dump what the window actually holds around it so the
        # report can say why the match failed instead of guessing.
        key = why.split("for ")[-1].split(" the ")[0]
        window = text[0][frm:]
        i = window.find(key)
        if i >= 0:
            print("    [debug] window around %r: %r" % (key, window[max(0, i - 120):i + 200]), flush=True)
        else:
            print("    [debug] %r not in window; window len %d tail %r" % (key, len(window), window[-200:]), flush=True)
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

    def run(which, command):
        """One run of the program: the probe table, the cases, and the end. `which` names the
           column (the windowed run and the child-of-the-shell run answer the same questions).
           The command writes the column to the marker file the program reads at its start, so
           the run knows which of the two tables it is under."""
        frm = at()
        give(command + "\r")
        if "window" in which:
            # The desktop's line lands mid-line after a console prompt redraw, so it is not
            # anchored; the console's own "opening in its own window" is the other proof.
            m = wait(r"(?m)(?:desktop: started appexec\.app as process \d+"
                     r"|appexec\.app: opening in its own window)", frm, 90, "the desktop to start the program",
                     must=False)
            print("    " + (m.group(0) if m else "THE DESKTOP DID NOT START IT"), flush=True)
            if m is None:
                bad[0] += 1
        m = wait(line(r"BEGIN uid=\d+ euid=\d+ column=(?:windowed|shell)"), frm, 90, "the program to say it began", must=False)
        print("    " + (m.group(0) if m else "THE PROGRAM NEVER BEGAN"), flush=True)
        if m is None:
            bad[0] += 1
            return
        frm += m.end()  # probes and cases each consume their own line; never re-match an earlier one
        # The probe table: one line per name, both places. Informational - it is the answer to
        # what a forked child may actually execute, and it is printed for the report.
        for p in PROBES:
            # Short wait: the probe lines are the record in serial.log (parsed after the run),
            # and a console redraw can glue one of them to a prompt line in a way that defeats
            # a live match. What matters for pacing is the first case line, which comes later.
            m = wait(line(r"probe %s=(\S+) /usr/bin/%s=(\S+)" % (p, re.escape(p[3:]))),
                     frm, 3, "the probe for %s" % p, must=False)
            if m:
                frm += m.end()
                print("    " + m.group(0).strip(), flush=True)
        cases = 0
        for name, secs in CASES:
            m = wait(line(name + r" (ok( .*)?$|WRONG .*$)"), frm, secs, "the `%s` case" % name, must=False)
            if m:
                frm += m.end()
                cases += 1
            print("    " + (m.group(0).strip() if m else "NO `%s` LINE IN %d s" % (name, secs)), flush=True)
            if m is None:
                bad[0] += 1
            elif m.group(1) != "ok" and not m.group(1).startswith("ok "):
                nope("the `%s` case failed (%s): %s" % (name, which, m.group(1).strip()))
        if cases == 0:
            nope("the %s column gave no case lines at all" % which)
        m = wait(line(r"END failures=(\d+)"), frm, a.end_tmo, "the program to finish", must=False)
        if m:
            frm += m.end()
        print("    " + (m.group(0) if m else "THE PROGRAM NEVER FINISHED"), flush=True)
        if m is None:
            bad[0] += 1
        elif int(m.group(1)) != 0:
            nope("the %s run itself counted %s failing cases" % (which, m.group(1)))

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

        # ---- the program and its tool, in through the emulated link
        srv[0], port = fetch([app, child, tool, empty], a.port)
        print("    served on port %d" % port, flush=True)
        got = ask("curl -f -o /tmp/appexec.app http://10.0.2.2:%d/%s;"
                  " curl -f -o /tmp/appexec-child.app http://10.0.2.2:%d/%s;"
                  " curl -f -o /tmp/appexec-tool.app http://10.0.2.2:%d/%s;"
                  " curl -f -o /tmp/appexec-empty.app http://10.0.2.2:%d/%s;"
                  " chmod 755 /tmp/appexec.app /tmp/appexec-child.app /tmp/appexec-tool.app /tmp/appexec-empty.app;"
                  " ls -l /tmp/appexec.app /tmp/appexec-child.app /tmp/appexec-tool.app /tmp/appexec-empty.app"
                  % (port, os.path.basename(app), port, os.path.basename(child),
                     port, os.path.basename(tool), port, os.path.basename(empty)), 240,
                  show="the programs, fetched from the host")
        for f in (app, child, tool, empty):
            if not got or str(os.path.getsize(f)) not in got:
                sys.exit("FAIL: the guest did not fetch %s (%d bytes expected)" % (f, os.path.getsize(f)))

        shot = 0
        if mon is not None:
            shot += 1
            grab(mon, a.out, "shot-%d-before" % shot)

        if a.probe:
            # a few representative cases, short deadlines: the point is the process table, not the suite
            global CASES
            CASES = (("shebang_sh", 30), ("spawnp_zsh", 30), ("fd_cloexec", 30),
                     ("system_exit3", 30), ("popen_echo", 30))
            a.end_tmo = 60
            print("probe: the child of the shell, then ps and a liveness echo", flush=True)
            run("shell", "mkdir -p /tmp/appexec; echo shell > /tmp/appexec/.run; cd /tmp/appexec && /tmp/appexec-child.app")
            pump(20)
            ps = ask("ps", 60, show="ps while (or after) the child app")
            print("    appexec on the table: %s" % (bool(ps and "appexec" in ps)), flush=True)
            ask("echo " + ALIVE, 60, show="the console, after the child app")
        else:
            # ---- run 1: the windowed program, the forked child of the desktop
            print("run 1: the windowed program", flush=True)
            run("windowed", "mkdir -p /tmp/appexec; echo windowed > /tmp/appexec/.run; /tmp/appexec.app")
            if mon is not None:
                shot += 1
                grab(mon, a.out, "shot-%d-after-windowed" % shot)

            # ---- run 2: the same program as a child of the built-in shell. It is packed without
            # the window bit, so the shell runs it in place instead of handing it to the desktop;
            # it starts in the working folder, where the relative-path case finds its script.
            print("run 2: the child of the shell", flush=True)
            run("shell", "mkdir -p /tmp/appexec; echo shell > /tmp/appexec/.run; cd /tmp/appexec && /tmp/appexec-child.app")
            # The console's own take of a #!/bin/sh script, the check the terminal engine must
            # keep: the built-in shell takes the `#!` line over, and the script's own exec of
            # the fetched tool resolves the way the base terminal resolved it.
            out = ask("printf '#!/bin/sh\\nexec /tmp/appexec-tool.app readout /etc/hostname\\n' > /tmp/s.sh;"
                      " chmod +x /tmp/s.sh; /tmp/s.sh; echo rc=$?", 240,
                      show="a #!/bin/sh script typed at the console, after the shell run")
            if not out or "rc=0" not in out or "readout" not in out:
                nope("the #!/bin/sh script at the console did not come back rc=0: %s" % (out or "nothing")[-200:])
            if mon is not None:
                shot += 1
                grab(mon, a.out, "shot-%d-after-shell" % shot)

        # ---- the console still answers, and nothing of either run is left
        out = ask("echo " + ALIVE, a.console_tmo, show="the console, after both runs")
        if not out or not re.search(r"(?m)^(?:root@bramble:~# )?%s$" % ALIVE, text[0][-4000:]):
            nope("the console did not answer after both runs")
        ps = ask("ps", a.console_tmo, show="the process table, after both runs")
        if ps and "appexec" in ps:
            nope("a process of the test is still on the table: %s" % ps.strip()[:400])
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
                             "--directory", folder], stdout=subprocess.DEVNULL,
                            stderr=subprocess.DEVNULL), port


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
    p.add_argument("--appdir", default=os.path.join(ROOT, "build/appexec-apps"))
    p.add_argument("--console-tmo", type=int, default=90, help="how long to wait for the console")
    p.add_argument("--end-tmo", type=int, default=240, help="how long to wait for the last line")
    p.add_argument("--probe", action="store_true",
                   help="shell column only, then ps and a liveness echo (debug the silence)")
    p.add_argument("--port", type=int, default=0, help="0 asks the system for one that is free")
    p.add_argument("--out", default="/tmp/wyse-appexec")
    p.add_argument("--smp", type=int, default=4)
    p.add_argument("--mem", default="2G")
    a = p.parse_args()
    a.work = a.out + "-work"
    return a


if __name__ == "__main__":
    sys.exit(main())
