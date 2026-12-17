#!/usr/bin/env python3
"""Do the settings commands answer on the Wyse console, line by line?

Boots a Wyse stick (never written), logs in on the serial line and runs each
command, comparing what it prints and its exit status.

usage: wyse-ctl-test.py STICK
"""
import importlib.util, os, re, select, shutil, subprocess, sys, tempfile, time

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("s2", os.path.join(HERE, "wyse-stage2-test.py"))
s2 = importlib.util.module_from_spec(spec)
spec.loader.exec_module(s2)
PROMPT = r"root@bramble:[^\n]*# "

# command, exit status, what must be there (each a line of its own), what must not
CASES = [
    ("ctl whoami", 0, [r"^name\troot$", r"^uid\t0$", r"^admin\t1$"], []),
    ("ctl set appearance dark", 0, [r"^ok"], []),
    ("ctl prefs", 0, [r"^appearance\t1$", r"^wallpaper\t"], []),
    ("ctl set appearance light", 0, [r"^ok"], []),
    ("ctl prefs", 0, [r"^appearance\t0$"], []),
    ("ctl set wallpaper picture /no/such.png", 1, [r"^ctl: "], []),
    ("ctl about", 0, [r"^version\t"], []),
    ("ctl disks", 0, [], [r"error"]),
    ("ctl wifi", 1, [r"^ctl: wifi: this machine has no Wi-Fi chip$"], [r"Raspberry"]),
    ("ctl display", 1, [r"^ctl: display: "], []),
    ("ctl nonsense", 1, [r"^ctl: "], []),
    ("ctl", 1, [r"^usage: ctl "], []),
    ("kioskctl status", 0, [r"(?i)kiosk"], [r"not available"]),
    ("lsusb", 0, [r"(?i)keyboard|hub|storage|device"], [r"not available"]),
    ("gpu", 1, [r"no 3D GPU driver"], []),
    ("swapctl -s", 0, [], [r"(?i)\bcard\b"]),
]


def main():
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    work = tempfile.mkdtemp(prefix="wyse-ctl-")
    for name, size in (("emmc-test.img", 256 << 20), ("sata-test.img", 1 << 30)):
        with open(os.path.join(work, name), "wb") as f:
            f.truncate(size)
    shutil.copyfile(s2.OVMF_VARS, os.path.join(work, "ovmf-vars-0.fd"))
    args, mon_path = s2.build_qemu_args(sys.argv[1], True, work, 4, "2G", boot_index=0)
    proc = subprocess.Popen(args, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    fd, text, end = proc.stdout.fileno(), "", time.monotonic() + 420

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
                return m
            pump(0.2)
        raise SystemExit("FAIL: never saw %r; last lines:\n%s" % (rx, text[-600:]))

    bad = 0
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
        wait(PROMPT, 0, 60)
        pump(2)
        for n, (cmd, status, want, never) in enumerate(CASES):
            at = len(text)
            os.write(proc.stdin.fileno(), (cmd + "; echo status-%d $?\r" % n).encode())
            m = wait(r"(?m)^status-%d (\d+)" % n, at, 30)
            # The echoed command line is not part of the answer.
            out = text[at:at + m.start()].replace("\r", "").split("\n", 1)[-1]
            wrong = ["no line matches %r" % w for w in want if not re.search("(?m)" + w, out)]
            wrong += ["%r is there" % w for w in never if re.search("(?m)" + w, out)]
            if int(m.group(1)) != status:
                wrong.append("status %s, not %d" % (m.group(1), status))
            print("%s  %s%s" % ("FAIL" if wrong else "ok  ", cmd, ": " + "; ".join(wrong) if wrong else ""))
            if wrong:
                bad += 1
                print("      " + out.strip().replace("\n", "\n      ")[:900])
            pump(0.5)
    finally:
        proc.kill()
        shutil.rmtree(work, ignore_errors=True)
    if bad:
        raise SystemExit("FAIL: %d of %d" % (bad, len(CASES)))
    print("PASS: %d commands" % len(CASES))


if __name__ == "__main__":
    main()
