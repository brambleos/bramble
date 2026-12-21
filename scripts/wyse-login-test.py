#!/usr/bin/env python3
"""Does the Wyse ask for a login only once the saved accounts are loaded?

1. A copy of the stick: log in with the built-in password, change it, shut down.
2. The same copy: the prompt must come after the startup volume, refuse the
   built-in password and take the new one.
3. The stick pulled as the kernel starts: the prompt must come after about 30 s,
   with a line that says why.

usage: wyse-login-test.py STICK
"""
import calendar, importlib.util, os, re, select, shutil, subprocess, sys, tempfile, time

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("s2", os.path.join(HERE, "wyse-stage2-test.py"))
s2 = importlib.util.module_from_spec(spec)
spec.loader.exec_module(s2)
PROMPT, NEW = r"root@bramble:[^\n]*# ", "Quarry-7-lantern"
LOADED = r"mount: usb\S+ bramble-packages"
LATE = r"The startup disk did not answer"
MONTHS = {m: i + 1 for i, m in enumerate("Jan Feb Mar Apr May Jun Jul Aug Sep Oct Nov Dec".split())}


def parse_date(s):
    """`Sat Dec 19 14:22:35 UTC 2026` -> epoch seconds, or None."""
    m = re.match(r"[A-Z][a-z]{2} ([A-Z][a-z]{2})\s+(\d{1,2}) (\d{2}):(\d{2}):(\d{2}) \S+ (\d{4})$", s)
    if not m:
        return None
    y, mo = int(m.group(6)), MONTHS.get(m.group(1))
    if not mo:
        return None
    return calendar.timegm([y, mo, int(m.group(2)), int(m.group(3)), int(m.group(4)), int(m.group(5)), 0, 0, 0])


def clock_check(m, label):
    """The wall clock must come from the battery clock, not the build time.

    The kernel prints its read of the hardware clock as
    `clock: YYYY-MM-DD HH:MM:SS UTC from rtc` before it is ready; the shell's
    `date -u` must answer from that value a few seconds later, not from the
    kernel's build time. A missing rtc line is a FAIL. If a network time set
    (`time: set from`) landed before the answer, this start proves nothing
    and fails as such; this test starts its machines without a network card, so
    that line cannot appear.
    """
    rtc_m = re.search(r"clock: (\d{4})-(\d{2})-(\d{2}) (\d{2}):(\d{2}):(\d{2}) UTC from rtc", m.text)
    if not rtc_m:
        print("FAIL  %s: no rtc clock line in the stream" % label, flush=True)
        return 1
    rtc = calendar.timegm([int(x) for x in rtc_m.groups()])
    start = m.at
    m.type("date -u")
    m.wait(PROMPT, 20)
    window = m.text[start:m.at]
    if "time: set from" in m.text[rtc_m.end():m.at]:
        print("FAIL  %s: a time set from the network came before the answer; this start proves nothing" % label, flush=True)
        return 1
    ans = re.search(r"^([A-Z][a-z]{2} [A-Z][a-z]{2} +\d{1,2} \d{2}:\d{2}:\d{2} \S+ \d{4})$", window, re.M)
    got = parse_date(ans.group(1)) if ans else None
    if got is None:
        print("FAIL  %s: the date answer is not recognisable:\n%s" % (label, window[-400:]), flush=True)
        return 1
    delta = got - rtc
    ok = 0 <= delta <= 120
    print("%s  %s: date -u answered %s, the rtc line said %s (%+d s)"
          % ("ok  " if ok else "FAIL", label,
             time.strftime("%Y-%m-%d %H:%M:%S", time.gmtime(got)),
             time.strftime("%Y-%m-%d %H:%M:%S", time.gmtime(rtc)), delta), flush=True)
    return 0 if ok else 1


class Machine:
    def __init__(self, stick, work, boot, network=True):
        shutil.copyfile(s2.OVMF_VARS, os.path.join(work, "ovmf-vars-%d.fd" % boot))
        args, self.mon = s2.build_qemu_args(stick, False, work, 4, "2G", boot_index=boot)
        args = [a + ",id=stk" if a.startswith("usb-storage,") else a for a in args]
        # Other tests start their machines through this class and need the card (ssh,
        # wget, the card tools). This test asks for none, so that the time of day
        # cannot have come from the network when clock_check looks at it.
        if not network:
            drop = {k for i, a in enumerate(args) if a == "-netdev" or (a == "-device" and args[i + 1].startswith("virtio-net")) for k in (i, i + 1)}
            args = [a for i, a in enumerate(args) if i not in drop]
        if os.path.exists(self.mon):
            os.unlink(self.mon)
        self.proc = subprocess.Popen(args, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        self.text, self.at = "", 0

    def pump(self, secs):
        stop, fd = time.monotonic() + secs, self.proc.stdout.fileno()
        while time.monotonic() < stop:
            if select.select([fd], [], [], 0.1)[0]:
                got = os.read(fd, 65536)
                if not got:
                    return False
                self.text += s2.strip_ansi(got.decode("utf-8", "replace")).replace("\r", "")
        return True

    def wait(self, rx, secs):
        """The next match after the last one; its time."""
        stop = time.monotonic() + secs
        while time.monotonic() < stop:
            m = re.search(rx, self.text[self.at:])
            if m:
                self.at += m.end()
                return time.monotonic()
            if not self.pump(0.1):
                break
        raise SystemExit("FAIL: never saw %r; last lines:\n%s" % (rx, self.text[-1500:]))

    def type(self, line):
        self.pump(0.5)
        os.write(self.proc.stdin.fileno(), line.encode() + b"\r")

    def off(self):
        self.type("poweroff")
        try:
            end = time.monotonic() + 60
            while self.proc.poll() is None and time.monotonic() < end:
                self.pump(0.3)
        finally:
            if self.proc.poll() is None:
                self.proc.kill()
                raise SystemExit("FAIL: did not power off")


def check(ok, what):
    print("%s  %s" % ("ok  " if ok else "FAIL", what), flush=True)
    return 0 if ok else 1


def main():
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    work, bad, m = tempfile.mkdtemp(prefix="wyse-login-"), 0, None
    try:
        stick = os.path.join(work, "stick.img")
        shutil.copyfile(sys.argv[1], stick)
        for name, size in (("emmc-test.img", 256 << 20), ("sata-test.img", 1 << 30)):
            with open(os.path.join(work, name), "wb") as f:
                f.truncate(size)

        m = Machine(stick, work, 0, network=False)
        began = m.wait(r"ready in \d+ us", 120)
        os.write(m.proc.stdin.fileno(), b"root\rroot\r")      # before the prompt: must be dropped
        shown = m.wait(r"bramble login:", 90)
        first = m.text[:m.at]
        bad += check(re.search(LOADED, first), "first start: the prompt comes after the startup volume (%.1f s after ready)" % (shown - began))
        bad += check(not re.search(LATE, first), "first start: no word about a missing disk")
        m.pump(3)
        bad += check("assword" not in m.text[m.at:], "keys typed before the prompt are dropped")
        m.type("root"); m.wait("Password:", 10)
        m.type("root"); m.wait(PROMPT, 20)
        bad += clock_check(m, "first start")
        m.type("passwd"); m.wait("Current password:", 10)
        m.type("root"); m.wait("New password:", 10)
        m.type(NEW); m.wait(r"(?i)again|repeat|retype|once more", 10)
        m.type(NEW); m.wait("the password for root was changed", 20)
        m.wait(PROMPT, 10)
        m.off()

        m = Machine(stick, work, 1, network=False)
        began = m.wait(r"ready in \d+ us", 120)
        shown = m.wait(r"bramble login:", 90)
        bad += check(re.search(LOADED, m.text[:m.at]), "second start: the prompt comes after the startup volume (%.1f s after ready)" % (shown - began))
        m.type("root"); m.wait("Password:", 10)
        m.type("root"); m.wait("Login incorrect", 20)
        bad += check(True, "the built-in password is refused")
        m.wait(r"bramble login:", 10)
        m.type("root"); m.wait("Password:", 10)
        m.type(NEW); m.wait(PROMPT, 20)
        bad += check(True, "the new password is taken")
        m.type("zsh -c \"printf 'longenough1\\\\nlongenough1\\\\n' | adduser ann\"")
        m.wait(r"added ann|Password for ann", 20)
        bad += check("adduser: added ann" in m.text, "a password command takes its answers from another shell's pipe")
        m.wait(PROMPT, 10)
        m.type("usermod -aG admin ann"); m.wait(PROMPT, 10)
        m.type("sudo -u ann zsh -c 'echo x | sudo whoami; echo after-that'")
        m.wait(r"\nafter-that", 20)
        bad += check("typed at a terminal" in m.text, "sudo behind a pipe says that it needs a terminal and does not wait for ever")
        m.wait(PROMPT, 10)
        m.off()

        m = Machine(stick, work, 2, network=False)
        m.wait(r"x86_64 entry", 120)
        mon = s2.monitor_connect(m.mon)
        s2.monitor_send(mon, "device_del stk")
        began = m.wait(r"ready in \d+ us", 120)
        shown = m.wait(LATE, 90)
        m.wait(r"bramble login:", 5)
        bad += check(25 < shown - began < 60, "no startup disk: the prompt comes with its reason after %.1f s" % (shown - began))
        m.type("root"); m.wait("Password:", 10)
        m.type("root"); m.wait(PROMPT, 20)
        bad += check(True, "no startup disk: the built-in account works")
    finally:
        if m and m.proc.poll() is None:
            m.proc.kill()
        shutil.rmtree(work, ignore_errors=True)
    if bad:
        raise SystemExit("FAIL: %d" % bad)
    print("PASS")


if __name__ == "__main__":
    main()
