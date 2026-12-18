#!/usr/bin/env python3
import os
import re
import select
import subprocess
import sys
import time

# One factor for every budget (scripts/wyse-run.py passes it on the emulated
# x86; the Pi leaves it at 1).
SLOW = int(os.environ.get("BRAMBLE_SLOW", "1"))
ISA_EXIT = int(os.environ.get("BRAMBLE_ISA_EXIT", "0"))
TIMEOUT = 600 * SLOW
PROMPT = b"root@bramble:~# "

ARGS = """#!/bin/sh
echo "args $# [$1] [$2]"
for a in "$@"; do echo "arg <$a>"; done
exit 3
"""

FLOW = """#!/bin/sh
n=0
while [ $n -lt 3 ]; do n=$((n + 1)); done
echo "while $n"
for w in alpha beta; do printf '%s;' "$w"; done; echo
case "$1" in
    hello) echo "case hello" ;;
    *) echo "case other" ;;
esac
greet() { echo "function $1"; }
greet there
if [ "$(echo sub | tr a-z A-Z)" = SUB ]; then echo "if and command substitution"; fi
echo "count $(printf 'a\\nb\\nc\\n' | wc -l)"
cat <<EOF | sort | tr a-z A-Z
zeta
alpha
EOF
echo pipe-into-builtins | cut -c1-4 | rev
"""


def fail(why):
    print(f"\nFAIL: {why}")
    raise SystemExit(1)


class Guest:
    def __init__(self, qemu):
        self.proc = subprocess.Popen(qemu, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        self.out = b""
        self.deadline = time.time() + TIMEOUT
        self.checks = 0

    def read(self, seconds):
        r, _, _ = select.select([self.proc.stdout], [], [], seconds)
        if not r:
            return True
        chunk = os.read(self.proc.stdout.fileno(), 65536)
        if not chunk:
            return False
        self.out += chunk
        sys.stdout.write(chunk.decode(errors="replace"))
        sys.stdout.flush()
        return True

    def wait(self, pattern, seconds, since):
        end = min(self.deadline, time.time() + seconds)
        while True:
            m = re.compile(pattern).search(self.out, since)
            if m or time.time() >= end or not self.read(0.05):
                return m

    def send(self, text):
        self.proc.stdin.write(text.encode())
        self.proc.stdin.flush()

    def check(self, command, expect, status=0, absent=(), seconds=60):
        start = len(self.out)
        self.send(command + "; echo end $?\r")
        m = self.wait(rb"\nend (\d+)\r\n", seconds, start)
        if not m:
            fail(f"'{command}' did not finish within {seconds} s")
        if not self.wait(re.escape(PROMPT), 10, m.end()):
            fail(f"no prompt after '{command}'")
        echo = self.out.find(b"; echo end $?", start)
        begin = self.out.find(b"\n", echo) if echo >= 0 else start
        text = self.out[begin : m.start() + 1].decode(errors="replace")
        for e in expect:
            if e not in text:
                fail(f"'{command}' did not print {e!r}")
        for a in absent:
            if a in text:
                fail(f"'{command}' printed {a!r}")
        if "unknown system call" in text:
            fail(f"'{command}' made a system call Bramble does not have: {text.strip()!r}")
        if int(m.group(1)) != status:
            fail(f"'{command}' ended with {m.group(1).decode()}, expected {status}")
        self.checks += 1
        return text

    def close(self):
        if self.proc.poll() is None:
            self.proc.kill()


def main():
    apps, usr, cpio, qemu = sys.argv[1], sys.argv[2], sys.argv[3], sys.argv[4:]
    if not os.path.isfile(os.path.join(usr, "bin", "zsh")):
        fail(f"{usr}/bin/zsh is not built (make zsh)")
    for name, text in (("args.sh", ARGS), ("flow.sh", FLOW)):
        with open(os.path.join(apps, name), "w") as f:
            f.write(text)
    mkcpio = os.path.join(os.path.dirname(os.path.abspath(__file__)), "mkcpio.py")
    subprocess.run([sys.executable, "-I", mkcpio, cpio, f"apps={apps}", f"usr=@{usr}"], check=True)
    g = Guest(qemu)
    try:
        if not g.wait(rb"bramble login: ", 120, 0):
            fail("no login prompt")
        g.send("root\r")
        time.sleep(0.3)
        g.send("root\r")
        if not g.wait(re.escape(PROMPT), 20, 0):
            fail("root could not log in over serial: the serial console should stay the kernel's own shell")
        g.check("ls -l /bin/sh /bin/zsh", ["/bin/sh -> /usr/bin/zsh", "/bin/zsh -> /usr/bin/zsh"])
        g.check("cat /etc/shells; grep root /etc/passwd", ["/bin/zsh", "root:x:0:0:root:/root:/bin/zsh"])
        g.check("ls /usr/share/zsh/5.9.2/functions | grep -c _ls; ls /usr/share/licenses/zsh", ["LICENCE", "COPYING.ncurses"])
        g.check("/bin/sh -c 'echo $ZSH_VERSION $0; [[ -o shwordsplit ]] && echo emulating-sh'", ["5.9.2 /bin/sh", "emulating-sh"])
        g.check("/bin/sh -c 'i=0; while [ $i -lt 5 ]; do i=$((i + 2)); done; for x in a b; do echo for-$x; done; case $i in 6) echo case-6;; esac; f() { echo fn-$1; }; f ok; if true; then echo if-then; fi'",
                ["for-a", "for-b", "case-6", "fn-ok", "if-then"])
        g.check("/bin/sh -c 'exit 7'", [], status=7)
        g.check("cp /Applications/args.sh /Applications/flow.sh /tmp/; chmod 755 /tmp/args.sh /tmp/flow.sh", [])
        g.check("zsh -c \"/tmp/args.sh one 'two words'\"", ["args 2 [one] [two words]", "arg <one>", "arg <two words>"], status=3)
        g.check("sh /tmp/flow.sh hello", ["while 3", "alpha;beta;", "case hello", "function there", "if and command substitution", "count 3", "ALPHA\r\nZETA", "epip"])
        g.check("/bin/sh /tmp/flow.sh", ["case other"])
        g.check("zsh -c '[ $(ls /etc | wc -l) -gt 5 ] && echo one-per-line; ls /etc | grep \"^zshrc$\"; cp /etc/shells /tmp/shells; cat /tmp/shells | head -1; uname -s; pwd; help | grep -c chsh'", ["one-per-line", "zshrc", "/bin/sh", "Bramble", "/root"])
        g.check("zsh -c 'yes | head -2 | wc -l; seq 100000 | tail -1; printf \"b\\na\\n\" | env cat | sort | tr a-z A-Z'", ["2\r\n100000\r\nA\r\nB"])
        g.check("zsh -c 'cd /tmp && pwd && export X=exported && printenv X; type ls; whence -p help'", ["/tmp", "exported", "ls is /bin/ls", "/bin/help"])
        g.check("zsh -c 'command -v czsh; which czsh; [ -f /bin/czsh ] && [ -x /bin/czsh ] && echo configure-finds-it; ls -l /bin/czsh'",
                ["/bin/czsh\r\n/bin/czsh", "configure-finds-it", "/bin/czsh -> /Applications/czsh.app"])
        g.check("chsh", ["The login shell for root is /bin/zsh", "/bin/sh /bin/zsh"])
        g.check("chsh -s /bin/bash", ["chsh: /bin/bash is not listed in /etc/shells"], status=1)
        g.check("chsh -s /bin/sh; grep root /etc/passwd", ["the login shell for root is now /bin/sh", "root:x:0:0:root:/root:/bin/sh"])
        g.check("chsh -s /bin/zsh; grep root /etc/passwd", ["root:x:0:0:root:/root:/bin/zsh"])
        g.check("czsh.app posix", ["czsh ok"], absent=["FAILED"], seconds=120)
        g.check("czsh.app pty", ["czsh ok", "Ctrl-Z stops a program ok", "fg continues it ok"], absent=["FAILED"], seconds=180)
        start = len(g.out)
        g.send("poweroff\r")
        g.wait(rb"input test: done", 20, start)
        g.proc.wait(timeout=20)
        g.read(0.5)
        if g.proc.returncode != ISA_EXIT:
            fail(f"kernel exited with {g.proc.returncode}, expected {ISA_EXIT}")
        print(f"\nPASS: {g.checks} checks: /bin/sh and /bin/zsh are zsh 5.9.2 with its function library and licence; sh -c, #!/bin/sh scripts with arguments, sh script.sh, "
              "if/for/while/case/functions, $(...), here-documents and pipes into the kernel's own commands; system(), popen() and posix_spawn of /bin/sh from C; "
              "chsh; an interactive login zsh in a pty with the prompt, history, arrow, Home, End, Delete and Option word keys, Ctrl-C, Ctrl-Z, jobs, fg and background jobs; "
              "the serial console keeps the kernel's own shell")
    finally:
        g.close()


main()
