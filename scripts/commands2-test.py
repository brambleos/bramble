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
    g.check("mkdir /tmp/t", [], "creating /tmp/t")
    g.check("mkdir -p /tmp/t/d", [], "creating /tmp/t/d")
    g.check("printf 'x\\n' > /tmp/t/d/f1", [], "creating /tmp/t/d/f1")
    g.check("printf 'y\\n' > /tmp/t/f2", [], "creating /tmp/t/f2")
    g.check("printf 'h\\n' > /tmp/t/.h", [], "creating /tmp/t/.h")
    g.check("printf 'name size\\nbramble 12345\\nx 7\\n' > /tmp/col", [], "creating /tmp/col")
    g.check("printf 'a:1\\nbb:22\\n' > /tmp/col2", [], "creating /tmp/col2")
    g.check("printf 'a 1\\nb 2\\nc 3\\n' > /tmp/j1", [], "creating /tmp/j1")
    g.check("printf 'a x\\nc y\\n' > /tmp/j2", [], "creating /tmp/j2")
    g.check("printf 'a,1\\nb,2\\n' > /tmp/j3", [], "creating /tmp/j3")
    g.check("printf 'a,x\\n' > /tmp/j4", [], "creating /tmp/j4")
    g.check("printf 'abc' > /tmp/k1", [], "creating /tmp/k1")
    g.check("printf '' > /tmp/k2", [], "creating /tmp/k2")
    g.check("printf '123456789' > /tmp/k3", [], "creating /tmp/k3")
    g.check("printf 'hello\\n' > /tmp/ftext", [], "creating /tmp/ftext")
    g.check("printf '' > /tmp/fempty", [], "creating /tmp/fempty")
    g.check("printf 'caf\\xc3\\xa9 au lait\\tok\\n' > /tmp/futf8", [], "creating /tmp/futf8")
    g.check("printf 'tab\\there\\n' > /tmp/ftab", [], "creating /tmp/ftab")
    g.check("printf 'a\\x00b\\x01' > /tmp/fbin", [], "creating /tmp/fbin")
    g.check("mkdir /tmp/fdir", [], "creating /tmp/fdir")
    g.check("printf '%%PDF-1.4\\n' > /tmp/fpdf", [], "creating /tmp/fpdf")
    g.check("mkdir /tmp/x", [], "creating /tmp/x")
    g.check("printf 'a\\nb\\nc\\n' > /tmp/sh", [], "creating /tmp/sh")


def run_checks(g):
    g.check("cal 2 2024", ["   February 2024", "Su Mo Tu We Th Fr Sa", "             1  2  3",
                           " 4  5  6  7  8  9 10", "11 12 13 14 15 16 17", "18 19 20 21 22 23 24",
                           "25 26 27 28 29"], "cal 2 2024")
    g.check("cal 2 1900", ["   February 1900", "Su Mo Tu We Th Fr Sa", "             1  2  3",
                           " 4  5  6  7  8  9 10", "11 12 13 14 15 16 17", "18 19 20 21 22 23 24",
                           "25 26 27 28"], "cal 2 1900 is not a leap year")
    g.check("expr 2 + 3 \\* 4", ["14"], "expr 2 + 3 * 4")
    g.check("expr 7 / 2", ["3"], "expr 7 / 2")
    g.check("expr 7 % 3", ["1"], "expr 7 % 3")
    g.check("expr 3 \\< 5", ["1"], "expr 3 < 5")
    g.check("expr 5 \\> 3; echo rc=$?", ["1", "rc=0"], "expr 5 > 3")
    g.check("expr length hello", ["5"], "expr length hello")
    g.check("expr substr hello 2 3", ["ell"], "expr substr hello 2 3")
    g.check("expr index hello l", ["3"], "expr index hello l")
    g.check("expr ( 2 + 3 ) \\* 4", ["20"], "expr with parentheses")
    g.check("expr abc = abc", ["1"], "expr string equality")
    g.check("expr hello = world; echo rc=$?", ["0", "rc=1"], "expr false result has status 1")
    g.check("expr 1 / 0; echo rc=$?", ["expr: division by zero", "rc=2"], "expr division by zero")
    g.check("expr 2 +; echo rc=$?", ["expr: syntax error", "rc=2"], "expr syntax error")
    g.check("shuf -i 1-5 | sort", ["1", "2", "3", "4", "5"], "shuf -i 1-5")
    g.check("shuf -n 2 -i 1-9 | wc -l", ["2"], "shuf -n 2 -i 1-9")
    g.check("shuf /tmp/sh | sort", ["a", "b", "c"], "shuf of a file")
    g.check("shuf -e red green blue | sort", ["blue", "green", "red"], "shuf -e")
    g.check("realpath /tmp/../tmp//x/.", ["/tmp/x"], "realpath of the example")
    g.check("cd /; realpath ./tmp/../tmp//x/.; cd ~", ["/tmp/x"], "realpath of a relative path")
    g.check("realpath /nope; echo rc=$?", ["realpath: /nope: No such file or directory", "rc=1"], "realpath of a missing path")
    g.check("realpath -m /nope/../x", ["/x"], "realpath -m")
    g.check("tree /tmp/t", ["/tmp/t", "├── d", "│   └── f1", "└── f2", "", "1 directory, 2 files"], "tree of a small directory")
    g.check("tree -a /tmp/t", ["/tmp/t", "├── .h", "├── d", "│   └── f1", "└── f2", "", "1 directory, 3 files"], "tree -a")
    g.check("tree -d /tmp/t", ["/tmp/t", "└── d", "", "1 directory, 0 files"], "tree -d")
    g.check("tree -L 1 /tmp/t", ["/tmp/t", "├── d", "└── f2", "", "1 directory, 1 file"], "tree -L 1")
    g.check("tree /nope; echo rc=$?", ["/nope [error opening dir]", "rc=1"], "tree of a missing directory")
    g.check("tree -z /tmp/t", ["tree: invalid option -- 'z'", "Try 'help tree' for more information."], "an unknown option")
    g.check("file /tmp/ftext", ["/tmp/ftext: ASCII text"], "file of a text file")
    g.check("file /tmp/fempty", ["/tmp/fempty: empty"], "file of an empty file")
    g.check("file /tmp/futf8", ["/tmp/futf8: Unicode text, UTF-8 text"], "file of UTF-8 text with ASCII letters")
    g.check("file /tmp/ftab", ["/tmp/ftab: ASCII text"], "file of ASCII text with a tab")
    g.check("file /tmp/fbin", ["/tmp/fbin: data"], "file of binary data")
    g.check("file /tmp/fdir", ["/tmp/fdir: directory"], "file of a directory")
    g.check("file /tmp/fpdf", ["/tmp/fpdf: PDF document"], "file of a PDF")
    g.check("file /nope; echo rc=$?", ["/nope: cannot open", "rc=1"], "file of a missing file")
    g.check("column -t /tmp/col", ["name     size", "bramble  12345", "x        7"], "column -t")
    g.check("column /tmp/col", ["name size", "bramble 12345", "x 7"], "column without -t")
    g.check("column -t -s: /tmp/col2", ["a   1", "bb  22"], "column -t -s:")
    g.check("join /tmp/j1 /tmp/j2", ["a 1 x", "c 3 y"], "join")
    g.check("join -t, /tmp/j3 /tmp/j4", ["a,1,x"], "join -t")
    g.check("cksum /tmp/k1", ["1219131554 3 /tmp/k1"], "cksum of abc")
    g.check("cksum /tmp/k2", ["4294967295 0 /tmp/k2"], "cksum of nothing")
    g.check("cksum /tmp/k3", ["930766865 9 /tmp/k3"], "cksum of 123456789")
    g.check("printf 'abc' | cksum", ["1219131554 3"], "cksum from stdin")
    # The kernel words the notice for where the account landed: on a card or
    # stick it just says so, in memory it says it lasts until the restart. The
    # Pi's virt board has no store; the Wyse stick is the store.
    notice = "" if os.environ.get("BRAMBLE_PERSIST") else " (there is no SD card, so this lasts until the next restart)"
    g.check("printf 'secret123\\nsecret123\\n' | adduser alice",
            [f"adduser: added alice (uid 1000) with the home folder /home/alice{notice}"], "adding alice")
    g.check("sudo -u alice timesync; echo rc=$?", ["timesync: cannot set date: Operation not permitted", "rc=1"], "timesync as a user")
    # A board without a Wi-Fi chip compiles the command down to a refusal of
    # its own (src/shell/unavail.rs), which is what the Wyse answers, and the
    # permission check behind it never runs there. The test says which it is.
    stub = ["wifi: this machine has no Wi-Fi chip", "rc=1"] if os.environ.get("BRAMBLE_NO_WIFI") else None
    for action in ("connect Lab secret123", "disconnect", "forget Lab"):
        want = stub if stub else ["wifi: only an administrator can change network settings", "rc=1"]
        g.check(f"sudo -u alice wifi {action}; echo rc=$?", want, f"wifi {action} as a user")
    g.check("sudo -u alice wifi known", (["wifi: this machine has no Wi-Fi chip"] if stub else None) or ["no remembered networks"], "wifi known as a user")
    g.check("wifi disconnect; echo rc=$?", stub if stub else ["wifi: no Wi-Fi hardware on this board", "rc=1"], "wifi disconnect as root")
    g.check("curl https://example.com; echo rc=$?", ["curl: (1) HTTPS is not supported yet", "rc=1"], "curl prints its errors")
    g.check("curl -s https://example.com; echo rc=$?", ["rc=1"], "curl -s hides its errors")
    g.check("curl -sS https://example.com; echo rc=$?", ["curl: (1) HTTPS is not supported yet", "rc=1"], "curl -sS shows its errors")
    g.check("help wifi", ["Usage: wifi status | scan | connect SSID [PASSWORD] | disconnect | known | forget SSID",
                          "show, scan for, join and forget Wi-Fi networks"], "help wifi")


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
    print("PASS: second batch of shell commands on virt: cal, cksum, column, expr, file, join, realpath, shuf, tree, root-only timesync and wifi, wifi usage, curl -s and -S")
    return 0


if __name__ == "__main__":
    sys.exit(main())