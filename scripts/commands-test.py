#!/usr/bin/env python3
import os
import select
import subprocess
import sys
import time

# One factor for every budget (scripts/wyse-run.py passes it on the emulated
# x86; the Pi leaves it at 1).
SLOW = int(os.environ.get("BRAMBLE_SLOW", "1"))
ISA_EXIT = int(os.environ.get("BRAMBLE_ISA_EXIT", "0"))
TIMEOUT = 300 * SLOW

SHA256_ABC = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
SHA256_EMPTY = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
MD5_ABC = "900150983cd24fb0d6963f7d28e17f72"
MD5_EMPTY = "d41d8cd98f00b204e9800998ecf8427e"

XXD_ABC = "00000000: 6162 630a" + " " * 32 + "abc."
XXD_SL = "00000001: 6263" + " " * 35 + "  bc"
HEXDUMP_ABC = "00000000  61 62 63 0a" + " " * 39 + "|abc.|"
OD_C = "0000000" + "".join(["   a", "   b", "   c", "  \\n"])


class Guest:
    def __init__(self, qemu):
        self.proc = subprocess.Popen(qemu, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        self.out = b""
        self.deadline = time.time() + TIMEOUT

    def pump(self, until, seconds, since=0):
        end = min(self.deadline, time.time() + seconds * SLOW)
        while time.time() < end:
            if until is not None and until.encode() in self.out[since:]:
                return True
            r, _, _ = select.select([self.proc.stdout], [], [], 0.1)
            if r:
                chunk = os.read(self.proc.stdout.fileno(), 4096)
                if not chunk:
                    break
                self.out += chunk
                sys.stdout.write(chunk.decode(errors="replace"))
                sys.stdout.flush()
        return until is not None and until.encode() in self.out[since:]

    def fail(self, why):
        print(f"\nFAIL: {why}")
        raise SystemExit(1)

    def expect(self, text, why, seconds=20, since=0):
        if not self.pump(text, seconds, since):
            self.fail(why)

    def write(self, text):
        self.proc.stdin.write(text.encode())
        self.proc.stdin.flush()

    def check(self, command, expect, why, seconds=30):
        start = len(self.out)
        self.write(command + "\r")
        if not self.pump("# ", seconds, start):
            self.fail(f"no prompt after: {why}")
        end = self.out.index(b"# ", start)
        region = self.out[start:end].decode(errors="replace")
        lines = region.split("\r\n")
        if lines[0] != command:
            self.fail(f"{why}: the command line did not echo back cleanly: {lines[0]!r}")
        got = lines[1:-1]
        if got != expect:
            self.fail(f"{why}: got {got!r}, expected {expect!r}")

    def login(self):
        self.expect("bramble login: ", "kernel did not reach the login prompt", 90)
        time.sleep(0.3)
        self.write("root\r")
        self.expect("Password: ", "no password prompt", 10)
        self.write("root\r")
        self.expect("root@bramble:~# ", "root could not log in over the serial line", 10)

    def finish(self):
        start = len(self.out)
        self.write("poweroff\r")
        self.expect("input test: done", "poweroff did not end the test", 20, start)
        self.proc.wait(timeout=20)
        self.pump(None, 1)
        if self.proc.returncode != ISA_EXIT:
            self.fail(f"kernel exited with {self.proc.returncode}, expected {ISA_EXIT}")

    def close(self):
        if self.proc.poll() is None:
            self.proc.kill()


def make_files(g):
    g.check("printf 'abc\\n' > /tmp/xx", [], "creating /tmp/xx")
    g.check("printf 'one\\n\\ntwo\\n' > /tmp/nl", [], "creating /tmp/nl")
    g.check("printf 'aaaa bbbb cccc\\n' > /tmp/fold", [], "creating /tmp/fold")
    g.check("printf 'a\\tb\\n' > /tmp/tabs", [], "creating /tmp/tabs")
    g.check("printf '        a\\n        b\\n' > /tmp/lead", [], "creating /tmp/lead")
    g.check("printf 'a        b\\n' > /tmp/mid", [], "creating /tmp/mid")
    g.check("printf 'a\\nb\\n' > /tmp/p1", [], "creating /tmp/p1")
    g.check("printf 'c\\nd\\n' > /tmp/p2", [], "creating /tmp/p2")
    g.check("printf 'a\\nb\\nd\\n' > /tmp/cA", [], "creating /tmp/cA")
    g.check("printf 'b\\nc\\nd\\n' > /tmp/cB", [], "creating /tmp/cB")
    g.check("printf 'abc' > /tmp/c1", [], "creating /tmp/c1")
    g.check("printf 'abd' > /tmp/c2", [], "creating /tmp/c2")
    g.check("printf 'abcx' > /tmp/c3", [], "creating /tmp/c3")


def run_checks(g):
    g.check("arch", ["aarch64"], "arch")
    g.check("nproc", ["4"], "nproc on four cores")
    g.check("nl /tmp/nl", ["     1\tone", "       ", "     2\ttwo"], "nl with an empty line")
    g.check("nl -b a /tmp/nl", ["     1\tone", "     2\t", "     3\ttwo"], "nl -b a")
    g.check("fold -w 5 /tmp/fold", ["aaaa ", "bbbb ", "cccc"], "fold -w 5")
    g.check("fold -w 5 -s /tmp/fold", ["aaaa ", "bbbb ", "cccc"], "fold -w 5 -s")
    g.check("paste /tmp/p1 /tmp/p2", ["a\tc", "b\td"], "paste")
    g.check("paste -d, /tmp/p1 /tmp/p2", ["a,c", "b,d"], "paste -d")
    g.check("paste -s /tmp/p1 /tmp/p2", ["a\tb", "c\td"], "paste -s")
    g.check("expand /tmp/tabs", ["a       b"], "expand")
    g.check("expand -t 4 /tmp/tabs", ["a   b"], "expand -t 4")
    g.check("unexpand /tmp/lead", ["\ta", "\tb"], "unexpand of leading spaces on every line")
    g.check("unexpand /tmp/mid", ["a        b"], "unexpand leaves inner runs alone by default")
    g.check("unexpand -a /tmp/mid", ["a\t b"], "unexpand -a to the tab stop")
    g.check("cmp /tmp/c1 /tmp/c2; echo rc=$?", ["/tmp/c1 /tmp/c2 differ: byte 3, line 1", "rc=1"], "cmp of two different files")
    g.check("cmp /tmp/c1 /tmp/c1; echo rc=$?", ["rc=0"], "cmp of identical files")
    g.check("cmp /tmp/c1 /tmp/c3; echo rc=$?", ["cmp: EOF on /tmp/c1 after byte 3", "rc=1"], "cmp with a prefix")
    g.check("comm /tmp/cA /tmp/cB", ["a", "\t\tb", "\tc", "\t\td"], "comm")
    g.check("comm -1 /tmp/cA /tmp/cB", ["\tb", "c", "\td"], "comm -1")
    g.check("xxd /tmp/xx", [XXD_ABC], "xxd of abc")
    g.check("xxd -s 1 -l 2 /tmp/xx", [XXD_SL], "xxd -s 1 -l 2")
    g.check("hexdump -C /tmp/xx", [HEXDUMP_ABC, "00000004"], "hexdump -C of abc")
    g.check("od /tmp/xx", ["0000000 061141 005143", "0000004"], "od of abc")
    g.check("od -c /tmp/xx", [OD_C, "0000004"], "od -c of abc")
    g.check("factor 84", ["84: 2 2 3 7"], "factor 84")
    g.check("factor 1 4294967297 600851475143", ["1:", "4294967297: 641 6700417", "600851475143: 71 839 1471 6857"], "factor of 1 and composites")
    g.check("factor 18446744073709551557 18446744030759878681", ["18446744073709551557: 18446744073709551557", "18446744030759878681: 4294967291 4294967291"], "factor of a 64-bit prime and a square of two 32-bit primes")
    g.check("numfmt --to=iec 1500 10240", ["1.5K", "10K"], "numfmt --to=iec")
    g.check("numfmt --to=iec 1024 1048576 500 10239 1048575", ["1.0K", "1.0M", "500", "10K", "1.0M"], "numfmt edges")
    g.check("printf 'abc' | sha256sum", [SHA256_ABC + "  -"], "sha256 of abc from stdin")
    g.check("printf '' | sha256sum", [SHA256_EMPTY + "  -"], "sha256 of nothing from stdin")
    g.check("printf 'abc' | md5sum", [MD5_ABC + "  -"], "md5 of abc from stdin")
    g.check("printf '' | md5sum", [MD5_EMPTY + "  -"], "md5 of nothing from stdin")
    g.check("printf 'abc' > /tmp/h; sha256sum /tmp/h", [SHA256_ABC + "  /tmp/h"], "sha256 of a file")
    g.check("printf 'abc' > /tmp/h; md5sum /tmp/h", [MD5_ABC + "  /tmp/h"], "md5 of a file")
    g.check("nl /tmp/nope", ["nl: /tmp/nope: No such file or directory"], "a missing file")
    g.check("fold -z /tmp/fold", ["fold: invalid option -- 'z'", "Try 'help fold' for more information."], "an unknown option")


def main():
    qemu = sys.argv[1:]
    g = Guest(qemu)
    try:
        g.login()
        make_files(g)
        run_checks(g)
        g.finish()
    finally:
        g.close()
    print()
    print("PASS: shell text and number commands on virt: arch, nproc, nl, fold, paste, expand, unexpand, cmp, comm, xxd, hexdump, od, factor, numfmt, sha256sum, md5sum")
    return 0


if __name__ == "__main__":
    sys.exit(main())