#!/usr/bin/env python3
"""grep and sed at the serial console of the Dell, ten-odd commands deep.

The corpus in tools/regex-host covers what the matcher returns; this covers the
things a corpus of one-line runs cannot: more than one file on one sed run, a `-`
keeping its place among the files, the command form of an address, a pattern
damaged at the keyboard, the nesting limit answered from the kernel rather than
from the host, and that `thermal` is still in the command list.

usage: python3 -I scripts/wyse-run.py --label regex -- python3 scripts/regex-console-test.py @QEMU@
"""
import os
import select
import subprocess
import sys
import time

SLOW = int(os.environ.get("BRAMBLE_SLOW", "1"))
TIMEOUT = 300 * SLOW

# 40 nested groups: over the parser's limit of 32, so the answer is a message
# and not a stack overflow on a machine with a small stack.
DEEP = "(" * 40 + "a" + ")" * 40
OK_DEEP = "(" * 20 + "a" + ")" * 20


class Guest:
    def __init__(self, qemu):
        self.proc = subprocess.Popen(
            qemu, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT
        )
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
        print(f"ok: {why}")

    def login(self):
        self.expect("bramble login: ", "kernel did not reach the login prompt", 120)
        time.sleep(0.3)
        self.write("root\r")
        self.expect("Password: ", "no password prompt", 10)
        self.write("root\r")
        self.expect("root@bramble:~# ", "root could not log in over the serial line", 10)

    def close(self):
        if self.proc.poll() is None:
            self.proc.kill()


def make_files(g):
    g.check("mkdir -p /tmp/r", [], "creating /tmp/r")
    g.check("printf 'alpha\\nbeta\\n' > /tmp/r/f1", [], "creating f1")
    g.check("printf 'gamma\\ndelta\\nepsilon\\n' > /tmp/r/f2", [], "creating f2")
    g.check("printf 'aaa\\n' > /tmp/r/aaa", [], "creating aaa")
    g.check("printf 'aa\\nab\\n' > /tmp/r/aa", [], "creating aa")
    g.check("printf 'one two\\nthree\\n' > /tmp/r/w", [], "creating w")
    g.check(
        "printf '/usr/bin/nc 1\\n/usr/bin/ssh 2\\n/usr/bin/x 3\\n' > /tmp/r/services",
        [],
        "creating services",
    )


def run_checks(g):
    # 1. The command list still carries what an earlier merge lost.
    g.check(
        "help thermal; echo rc=$?",
        [
            "Usage: thermal [status] | limits",
            "show the package thermal line; limits reads _PSV/_CRT now (root only)",
            "rc=0",
        ],
        "thermal is in the command list",
    )
    # 2. The alternation the job asks for, on a file.
    g.check(
        'grep -E "bin/(nc|ssh)" /tmp/r/services',
        ["/usr/bin/nc 1", "/usr/bin/ssh 2"],
        'grep -E "bin/(nc|ssh)"',
    )
    # 3. With -e, what follows is a file, not the script.
    g.check("sed -e 's/a/b/' /tmp/r/f1", ["blpha", "betb"], "sed -e 's/a/b/' FILE edits FILE")
    # 4. Two files are one stream: $ is the last line of the last file.
    g.check("sed -n '$p' /tmp/r/f1 /tmp/r/f2", ["epsilon"], "sed -n '$p' over two files")
    # 5. and line numbers run on across them.
    g.check("sed -n '1p;$p' /tmp/r/f1 /tmp/r/f2", ["alpha", "epsilon"], "1 and $ over two files")
    # 5b. A semicolon between two commands on one line, and an empty one.
    g.check(
        "sed 's/a/X/;s/l/L/' /tmp/r/f1",
        ["XLpha", "betX"],
        "a semicolon between two substitute commands",
    )
    g.check(
        "sed -n 'p;;$p' /tmp/r/f2",
        ["gamma", "delta", "epsilon", "epsilon"],
        "an empty command between semicolons is nothing",
    )
    # 6. A `-` keeps its place among the files.
    g.check(
        "printf 'q\\na\\n' | sed -e 's/a/X/' - /tmp/r/f1",
        ["q", "X", "Xlpha", "betX"],
        "a - among the files keeps its place",
    )
    # 7. A count, which is the -c path through the same matcher.
    g.check("grep -c a /tmp/r/f1", ["2"], "grep -c")
    # 8. Leftmost-longest, twice on one line, which is the -o path.
    g.check("grep -E -o '(a|aa)' /tmp/r/aaa", ["aa", "a"], "grep -E -o leftmost-longest")
    # 9. A back reference through sed.
    g.check("sed 's/\\(a\\)\\1/Y/' /tmp/r/aa", ["Y", "ab"], "a back reference in sed")
    # 10. A word address.
    g.check("grep -c '\\<on' /tmp/r/w", ["1"], "an address of a word boundary")
    # 11. A pattern damaged at the keyboard, and the status that goes with it.
    g.check("grep -e '\\(' /tmp/r/f1; echo rc=$?", ["grep: parentheses not balanced", "rc=2"],
            "a damaged pattern is reported as one")
    # 12. Nesting past the limit, answered from the kernel with a small stack.
    g.check(
        f"grep -E '{DEEP}' /tmp/r/f1; echo rc=$?",
        ["grep: parentheses nested too deep", "rc=2"],
        "40 nested groups are refused, not crashed on",
    )
    # 13. and inside the limit it still works.
    g.check(f"grep -E '{OK_DEEP}' /tmp/r/f1", ["alpha", "beta"], "20 nested groups still match")


def main():
    g = Guest(sys.argv[1:])
    try:
        g.login()
        make_files(g)
        run_checks(g)
        g.write("poweroff\r")
        g.pump(None, 8)
    finally:
        g.close()
    print()
    print(
        "PASS: grep and sed at the console: command list, alternation, sed -e FILE, "
        "$ over two files, - in place, -c, -o, back reference, word address, damaged "
        "pattern, nesting limit"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
