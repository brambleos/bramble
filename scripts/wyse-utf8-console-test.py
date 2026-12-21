#!/usr/bin/env python3
"""Letters outside ASCII, and a lone C1 control, through the serial console.

usage: wyse-utf8-console-test.py [--show] STICK

Every file here is written with octal escapes, so the keyboard in this test sends
nothing but ASCII and what comes back is the console's own doing; the answer is
read as the bytes the serial line carried, not as text, because the question is
which bytes arrived. A letter and a control are two cases: `303 237` is sharp s
and has to come whole, while a `233` that is on its own is the control it always
was and has to be answered as it always was, without taking the letters next to
it along. The long case is there because the console relay hands output over in
pieces, and a letter that straddles a piece is where a byte-by-byte look goes
wrong.

The last case types the letters instead, which is the other way a byte reaches
the console: the line discipline echoes what was typed, and the echo is drawn
from the same bytes.
"""
import argparse, importlib.util, os, re, select, shutil, sys, tempfile, time

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("login", os.path.join(HERE, "wyse-login-test.py"))
login = importlib.util.module_from_spec(spec)
spec.loader.exec_module(login)
s2 = login.s2
PROMPT, ZSH = r"root@bramble:[^\n]*# ", r"root@bramble [^\n]*# "
BEGIN, END = b"Qb", b"Qe"
DOUBLE = ("printf '\\303\\237' > /tmp/p; for i in $(seq 1 11); do cat /tmp/p /tmp/p > "
          "/tmp/q; mv /tmp/q /tmp/p; done; cp /tmp/p /tmp/u")

# How to make /tmp/u; what the serial line must carry; what it must not; the least
# the file may be. `None` for the second field means the case checks itself.
CASES = [
    ("sharp s, C3 9F", r"printf '\303\237' > /tmp/u", b"\xc3\x9f", None, 2),
    ("o with diaeresis, C3 B6", r"printf '\303\266' > /tmp/u", b"\xc3\xb6", None, 2),
    ("euro sign, E2 82 AC", r"printf '\342\202\254' > /tmp/u", b"\xe2\x82\xac", None, 3),
    ("grinning face, F0 9F 98 80", r"printf '\360\237\230\200' > /tmp/u", b"\xf0\x9f\x98\x80", None, 4),
    ("C2 9F, the encoding of a C1 control", r"printf '\302\237' > /tmp/u", b"\xc2\x9f", None, 2),
    ("a lone 9B between two letters", r"printf '\101\233\102' > /tmp/u",
     b"A\xef\xbf\xbdB", b"A\x9bB", 3),
    ("two thousand sharp s in a row", DOUBLE + "; wc -c < /tmp/u", None, b"\xef\xbf\xbd", 4096),
]


class Raw(login.Machine):
    """The same machine, keeping the bytes it was sent as well as the text."""

    def __init__(self, *args, **kw):
        super().__init__(*args, **kw)
        self.raw = bytearray()

    def type_raw(self, line):
        """Send the line as the bytes it spells, not as ASCII."""
        self.pump(0.5)
        os.write(self.proc.stdin.fileno(), line.encode("utf-8") + b"\r")

    def pump(self, secs):
        stop, fd = time.monotonic() + secs, self.proc.stdout.fileno()
        while time.monotonic() < stop:
            if select.select([fd], [], [], 0.1)[0]:
                got = os.read(fd, 65536)
                if not got:
                    return False
                self.raw += got
                self.text += s2.strip_ansi(got.decode("utf-8", "replace")).replace("\r", "")
        return True


def wire(m, make, least, show):
    """The bytes the serial line carried between the two markers, and the file's size."""
    m.type("%s; wc -c < /tmp/u" % make if "wc -c" not in make else make)
    m.wait(r"\n\d+\n", 90)
    size = int(re.findall(r"\n(\d+)\n", m.text[:m.at])[-1])
    at = len(m.raw)
    # The markers are put together by printf, so the line typed here does not hold
    # them and its echo cannot be mistaken for the answer.
    m.type("printf 'Q%s' b; cat /tmp/u; printf 'Q%s' e; echo")
    m.wait("Qe", 60)
    got = bytes(m.raw[at:])
    lo, hi = got.rfind(BEGIN), -1
    if lo >= 0:
        hi = got.find(END, lo + 2)
    between = got[lo + 2:hi] if lo >= 0 and hi > lo else b""
    if show:
        print("      file %d bytes; wire between the markers: %s" % (size, between.hex(" ")[:400]), flush=True)
    return size, between


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("stick")
    ap.add_argument("--show", action="store_true")
    A = ap.parse_args()
    work, bad, m = tempfile.mkdtemp(prefix="wyse-utf8-"), 0, None
    try:
        stick = os.path.join(work, "stick.img")
        shutil.copyfile(A.stick, stick)
        for name, size in (("emmc-test.img", 256 << 20), ("sata-test.img", 1 << 30)):
            with open(os.path.join(work, name), "wb") as f:
                f.truncate(size)
        m = Raw(stick, work, 0)
        m.wait(r"bramble login:", 240)
        m.type("root")
        m.wait("Password:", 20)
        m.type("root")
        m.wait(PROMPT, 40)
        m.pump(8)
        m.type("zsh")
        m.pump(4)
        m.wait(ZSH, 30)
        for what, make, want, no, least in CASES:
            size, between = wire(m, make, least, A.show)
            ok = size >= least and (want is None or want in between) and (no is None or no not in between)
            if ok and want is None:
                ok = between.count(b"\xc3\x9f") * 2 >= size - 2
            bad += login.check(ok, "%s: %d bytes in the file, the wire carried %s%s"
                               % (what, size, between.hex(" ")[:120],
                                  "" if ok else "; it was to carry %s and not %s" % (want and want.hex(" "), no and no.hex(" "))))
        # The other way in: typed, and sent back by the line discipline's echo.
        at = len(m.raw)
        m.type_raw("echo " + "".join(chr(c) for c in (0xDF, 0xF6, 0x20AC, 0x1F600)))
        m.wait(ZSH, 30)
        m.pump(2)
        echoed = bytes(m.raw[at:])
        whole = b"\xc3\x9f\xc3\xb6\xe2\x82\xac\xf0\x9f\x98\x80"
        bad += login.check(whole in echoed and b"\xef\xbf\xbd" not in echoed,
                           "the echo of four typed letters carries them whole: %s" % echoed.hex(" ")[:200])
        m.type("exit")
        m.pump(2)
        m.off()
        print("%s: %d of %d wrong" % ("FAIL" if bad else "PASS", bad, len(CASES) + 1))
        return 1 if bad else 0
    finally:
        if m and m.proc.poll() is None:
            m.proc.kill()
        shutil.rmtree(work, ignore_errors=True)


sys.exit(main())
