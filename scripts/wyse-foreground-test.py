#!/usr/bin/env python3
"""Does the desktop still answer while a command runs in the foreground of the console?

Boots a Wyse stick (never written), logs in, opens the desktop, starts `sleep` from
the serial line, then types into the Terminal window and opens Spotlight. The picture
must change both times.

usage: wyse-foreground-test.py STICK [--shots DIR]
"""
import argparse, importlib.util, os, re, select, shutil, subprocess, tempfile, time

HERE = os.path.dirname(os.path.abspath(__file__))
for c in (HERE, os.path.expanduser("~/Kod/bramble/scripts")):
    if os.path.exists(os.path.join(c, "wyse-stage2-test.py")):
        break
spec = importlib.util.spec_from_file_location("s2", os.path.join(c, "wyse-stage2-test.py"))
s2 = importlib.util.module_from_spec(spec)
spec.loader.exec_module(s2)
PROMPT = re.compile(r"root@bramble:~#")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("stick")
    ap.add_argument("--shots")
    ap.add_argument("--command", default="sleep 45", help="the console command to leave running")
    a = ap.parse_args()
    work = tempfile.mkdtemp(prefix="wyse-fg-")
    for name, size in (("emmc-test.img", 256 << 20), ("sata-test.img", 1 << 30)):
        with open(os.path.join(work, name), "wb") as f:
            f.truncate(size)
    shutil.copyfile(s2.OVMF_VARS, os.path.join(work, "ovmf-vars-0.fd"))
    args, mon_path = s2.build_qemu_args(a.stick, True, work, 4, "2G", boot_index=0)
    proc = subprocess.Popen(args, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    fd, text, end = proc.stdout.fileno(), "", time.monotonic() + 300

    def pump(secs):
        nonlocal text
        stop = time.monotonic() + secs
        while time.monotonic() < stop:
            if select.select([fd], [], [], 0.2)[0]:
                got = os.read(fd, 65536)
                if not got:
                    raise SystemExit("FAIL: QEMU ended early")
                text += s2.strip_ansi(got.decode("utf-8", "replace"))

    def wait(rx, start, secs):
        stop = min(end, time.monotonic() + secs)
        while time.monotonic() < stop:
            m = re.search(rx, text[start:])
            if m:
                return start + m.end()
            pump(0.3)
        raise SystemExit("FAIL: never saw %r; last lines:\n%s" % (rx, text[-600:]))

    def shot(name):
        path = os.path.join(a.shots or work, name + ".ppm")
        s2.monitor_send(mon, "screendump " + path)
        pump(2)
        return open(path, "rb").read()

    try:
        seq, mon = s2.LoginSequencer(), None
        while seq.fired < 2 and time.monotonic() < end:
            pump(0.4)
            step = seq.feed(text)
            if step is not None and step < 2:
                mon = mon or s2.monitor_connect(mon_path)
                pump(1)
                s2.send_usb(mon, s2.LOGIN_STEPS[step][1], 0.2)
                seq.mark_fired()
        at = wait(PROMPT.pattern, 0, 60)
        s2.send_usb(mon, "desktop present\n", 0.2)
        at = wait(r"desktop has the screen", at, 60)
        pump(6)
        for _ in range(4):
            if "started terminal.app" in text[at:]:
                break
            s2.send_usb(mon, "root\n", 0.3)
            pump(10)
        wait(r"started terminal\.app", at, 5)
        pump(15)
        at = len(text)
        os.write(proc.stdin.fileno(), a.command.encode() + b"\r")
        pump(3)
        if PROMPT.search(text[at:]):
            raise SystemExit("FAIL: the console command ended at once:\n" + text[at:])
        # Two askers: the Terminal window is a program of its own, Spotlight is drawn
        # by the window server. The menu bar (top 40 rows) holds the clock, so it
        # does not count.
        top, bad = 40 * 1920 * 3 + 32, []
        before = shot("before")
        for name, keys in (("terminal", "seq 1 20\n"), ("spotlight", None)):
            if keys:
                s2.send_usb(mon, keys, 0.2)
            else:
                s2.monitor_send(mon, "sendkey meta_l-spc")
            pump(5)
            after = shot(name)
            if PROMPT.search(text[at:]):
                raise SystemExit("FAIL: the console command ended before the pictures were taken")
            changed = sum(x != y for x, y in zip(before[top::3], after[top::3]))
            print("%s: %d pixels changed below the menu bar" % (name, changed))
            if changed < 3000:
                bad.append(name)
            before = after
        if bad:
            raise SystemExit("FAIL: no answer while `%s` ran on the console: %s" % (a.command, ", ".join(bad)))
        print("PASS: the desktop answers while `%s` runs on the console" % a.command)
    finally:
        proc.kill()
        proc.wait()
        shutil.rmtree(work, ignore_errors=True)


main()
