#!/usr/bin/env python3
"""The Wyse kernel on an emulator made to look like the real 5070.

0.159.0 left the 5070 with one core of four and a dead keyboard while every
check was green: the emulator has no thermal sensor, so the faulty lines never
ran. The stick for this
test is built with the feature `wyse-likedell` (x2APIC from the start, a package
sensor that reads 50 C), and the USB controller has one plain MSI, as the 5070's.
Last comes a flood of mouse reports, with a reader that this build makes late for
60 ms of every second: the driver's queue has to overflow, and nothing may break
(it stopped the machine up to 0.159.0).

Checks: every core online and running programs, the sensor armed and its handler
run, keys typed on the USB keyboard arriving whole and in order, mouse reports
arriving as they are made, and the USB interrupts taken.

usage: wyse-likedell-test.py STICK
       make BOARD=wyse test-wyse-likedell
"""
import importlib.util, os, re, select, shutil, subprocess, sys, tempfile, time

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("s2", os.path.join(HERE, "wyse-stage2-test.py"))
s2 = importlib.util.module_from_spec(spec)
spec.loader.exec_module(s2)
PROMPT = r"root@bramble:[^\n]*# "
WORD = "thequickbrownfoxjumpsoverthelazydog"
MOVES = 200


def main():
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    work = tempfile.mkdtemp(prefix="wyse-likedell-")
    for name, size in (("emmc-test.img", 256 << 20), ("sata-test.img", 1 << 30)):
        with open(os.path.join(work, name), "wb") as f:
            f.truncate(size)
    stick = os.path.join(work, "stick.img")
    shutil.copyfile(sys.argv[1], stick)
    with open(os.path.join(work, "cmdline.txt"), "w") as f:
        f.write("console\n")
    subprocess.run([sys.executable, "-I", os.path.join(HERE, "fatput.py"), stick, "2048", f.name, "cmdline.txt"], check=True, stdout=subprocess.DEVNULL)
    shutil.copyfile(s2.OVMF_VARS, os.path.join(work, "ovmf-vars-0.fd"))
    args, mon_path = s2.build_qemu_args(stick, True, work, 4, "2G", boot_index=0)
    args = [a + ",msix=off,msi=on" if a.startswith("qemu-xhci") else a for a in args]
    if not any(a.startswith("usb-mouse") for a in args):
        args += ["-device", "usb-mouse,bus=xhci.0"]
    proc = subprocess.Popen(args, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    fd, text, end, bad = proc.stdout.fileno(), "", time.monotonic() + 420, 0

    def pump(secs):
        nonlocal text
        stop = time.monotonic() + secs
        while time.monotonic() < stop:
            if select.select([fd], [], [], 0.02)[0]:
                got = os.read(fd, 65536)
                if not got:
                    raise SystemExit("FAIL: QEMU ended early:\n" + text[-600:])
                text += s2.strip_ansi(got.decode("utf-8", "replace")).replace("\r", "")

    def wait(rx, start, secs, must=True):
        stop = min(end, time.monotonic() + secs)
        while time.monotonic() < stop:
            m = re.search(rx, text[start:])
            if m:
                return m
            pump(0.05)
        if must:
            raise SystemExit("FAIL: no %r\n%s" % (rx, text[-900:]))
        return None

    def ask(cmd):
        at = len(text)
        os.write(proc.stdin.fileno(), (cmd + "; echo asked-$?\r").encode())
        m = wait(r"(?m)^asked-\d+", at, 30)
        return text[at:at + m.start()].split("\n", 1)[-1]

    def row(ok, what):
        nonlocal bad
        bad += not ok
        print(("ok    " if ok else "FAIL  ") + what, flush=True)

    try:
        wait("bramble login: ", 0, 300)
        pump(6)
        m = re.search(r"(\d) of (\d) cores online, (\d) run apps", text)
        row(bool(m) and m.groups() == ("4", "4", "3"), "cores: " + (m.group(0) if m else "no line"))
        row("irq: lapic x2apic" in text, "the local APIC runs as on the 5070 (x2apic)")
        row(not re.search(r"bramble: exception \d+", text), "no fault in the kernel")
        os.write(proc.stdin.fileno(), b"root\r")
        wait(r"(?i)password", 0, 30)
        os.write(proc.stdin.fileno(), b"root\r")
        wait(PROMPT, 0, 60)
        pump(2)
        out = ask("thermal")
        m = re.search(r"package 50 C.*interrupts (\d+)", out)
        row(bool(m) and int(m.group(1)) >= 1, "sensor: " + out.strip()[:150])
        mon = s2.monitor_connect(mon_path)
        if mon is None:
            raise SystemExit("FAIL: no monitor")
        at, t0 = len(text), time.monotonic()
        for k in ["e", "c", "h", "o", "spc"] + list(WORD) + ["ret"]:
            s2.monitor_send(mon, "sendkey %s 20" % k)
            pump(0.06)
        sent = time.monotonic()
        m = wait(r"(?m)^%s$" % WORD, at, 10, must=False)
        took = time.monotonic() - sent
        row(m is not None and took < 1.5, "keyboard: %d keys, the answer %.2f s after the last one" % (len(WORD) + 6, took))
        if m is None:
            print("      " + repr(text[at:][-200:]))
        one = ask("usb")
        for i in range(MOVES):
            s2.monitor_send(mon, "mouse_move %d %d" % ((3, 1) if i % 40 < 20 else (-3, -1)))
            pump(0.012)
        pump(0.5)
        two = ask("usb")
        numbers = lambda t: [int(n) for n in re.findall(r"(\d+) pointer events", t)]
        a, b = numbers(one), numbers(two)
        got = b[0] - a[0] if a and b else -1
        row(got >= MOVES * 9 // 10, "mouse: %d of %d moves arrived as reports of their own" % (got, MOVES))
        m = re.search(r"usb0: (\d+) interrupt\(s\)[^\n]*cores ([\d ,]+)", two)
        row(bool(m) and int(m.group(1)) > got, "USB interrupts: " + (m.group(0)[:110] if m else "no line"))
        full = lambda t: int((re.search(r"(\d+) pushed the oldest out", t) or [0, -1])[1])
        at = len(text)
        for i in range(1500):
            s2.monitor_send(mon, "mouse_move %d 1" % (2 if i % 2 else -2))
            time.sleep(0.004)
            if i % 100 == 0:
                pump(0.01)
                if re.search(r"panicked", text[at:]):
                    break
        pump(2)
        hit = re.search(r"[^\n]*panicked[^\n]*", text)
        row(hit is None, "flood: " + (hit.group(0)[:150] if hit else "no panic"))
        if hit is None:
            n = full(ask("usb"))
            row(n > 0, "flood: the queue overflowed %d time(s) and the machine answers" % n)
    finally:
        proc.kill()
        shutil.rmtree(work, ignore_errors=True)
    if bad:
        raise SystemExit("FAIL: %d wrong" % bad)
    print("PASS: the 5070's interrupt mode and sensor, four cores, keyboard and mouse")


if __name__ == "__main__":
    main()
