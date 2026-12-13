#!/usr/bin/env python3
import os
import re
import select
import subprocess
import sys
import time

TIMEOUT = 420
PROMPT = "root@bramble:~# "
LONG_LINE = 3000
TIMER_SECONDS = 41


class Guest:
    def __init__(self, qemu):
        self.proc = subprocess.Popen(qemu, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        self.out = b""
        self.deadline = time.time() + TIMEOUT

    def pump(self, until, seconds, since=0):
        end = min(self.deadline, time.time() + seconds)
        while time.time() < end:
            if until is not None and until.encode() in self.out[since:]:
                return True
            r, _, _ = select.select([self.proc.stdout], [], [], 0.1)
            if r:
                chunk = os.read(self.proc.stdout.fileno(), 65536)
                if not chunk:
                    break
                self.out += chunk
                sys.stdout.write(chunk.decode(errors="replace"))
                sys.stdout.flush()
        return until is not None and until.encode() in self.out[since:]

    def fail(self, why):
        print(f"\nFAIL: {why}")
        raise SystemExit(1)

    def write(self, text):
        self.proc.stdin.write(text.encode())
        self.proc.stdin.flush()

    def run(self, command, expect, why, seconds=30):
        start = len(self.out)
        self.write(command + "\r")
        if not self.pump(expect, seconds, start):
            self.fail(why)
        found = self.out.index(expect.encode(), start) + len(expect)
        if expect != PROMPT and not self.pump(PROMPT, seconds, found):
            self.fail(f"no prompt after: {why}")
        return self.out[start:].decode(errors="replace")

    def until(self, command, expect, why, seconds=30):
        end = time.time() + seconds
        while time.time() < end:
            if expect in self.run(command, PROMPT, why):
                return
            time.sleep(0.5)
        self.fail(why)

    def app(self, command, mode, seconds=60):
        text = self.run(command, f"ckgaps {mode}: ", f"'{command}' did not finish", seconds)
        bad = [l for l in text.splitlines() if l.startswith("BAD")]
        if bad or f"ckgaps {mode}: all ok" not in text:
            self.fail(f"'{command}': {bad or text[-600:]}")
        return text

    def login(self):
        if not self.pump("bramble login: ", 90):
            self.fail("kernel did not reach the login prompt")
        time.sleep(0.3)
        self.write("root\r")
        if not self.pump("Password: ", 10):
            self.fail("no password prompt")
        self.write("root\r")
        if not self.pump(PROMPT, 10):
            self.fail("root could not log in over the serial line")

    def finish(self):
        start = len(self.out)
        self.write("poweroff\r")
        if not self.pump("input test: done", 20, start):
            self.fail("poweroff did not end the test")
        self.proc.wait(timeout=20)
        self.pump(None, 1)
        if self.proc.returncode != 0:
            self.fail(f"kernel exited with {self.proc.returncode}")

    def close(self):
        if self.proc.poll() is None:
            self.proc.kill()


def without_network(qemu):
    out = []
    i = 0
    while i < len(qemu):
        if qemu[i] in ("-netdev", "-nic") or (qemu[i] == "-device" and i + 1 < len(qemu) and qemu[i + 1].startswith("virtio-net")):
            i += 2
            continue
        out.append(qemu[i])
        i += 1
    return out


def ramfs_size_kib(text):
    m = re.search(r"^ramfs\s+(\d+)\s+(\d+)\s+(\d+)", text, re.M)
    return (int(m.group(1)), int(m.group(2))) if m else (0, 0)


def boot(name, qemu, body, results):
    g = Guest(qemu)
    began = time.time()
    try:
        g.login()
        at_prompt = time.time()
        body(g, results)
        if time.time() - at_prompt > 85:
            print(f"\nnote: round {name} took {time.time() - at_prompt:.0f} s at the prompt; the test kernel stops after 90 s")
        g.finish()
    finally:
        g.close()
    print(f"\n== round {name} passed in {time.time() - began:.0f} s")


def networked(g, results):
    g.run("printf 'alicepass1\\nalicepass1\\n' | adduser alice", "uid 1000", "adduser failed")
    text = g.run("ifconfig", PROMPT, "ifconfig failed")
    for want in ("lo: flags=<UP,LOOPBACK,RUNNING>", "inet 127.0.0.1  netmask 255.0.0.0", "inet6 ::1  prefixlen 128"):
        if want not in text:
            g.fail(f"ifconfig did not show {want!r}")
    text = g.run("ip addr", PROMPT, "ip addr failed")
    for want in ("1: lo: <LOOPBACK,UP,LOWER_UP> mtu 65536", "inet 127.0.0.1/8 scope host lo", "inet6 ::1/128 scope host"):
        if want not in text:
            g.fail(f"ip addr did not show {want!r}")
    g.until("ip addr", "inet 10.0.2.15/24", "no DHCP lease")
    g.run("ping -c 2 127.0.0.1", "2 packets transmitted, 2 received", "ping to 127.0.0.1 failed")
    g.run("ping -c 1 10.0.2.15", "1 packets transmitted, 1 received", "ping to our own address failed")
    g.run("ping6 -c 1 ::1", "1 packets transmitted, 1 received", "ping6 to ::1 failed")
    g.app("ckgaps.app loop 10.0.2.15", "loop")
    results.append("loopback TCP (1 MiB each way, half-closed) and UDP on 127.0.0.1, 127.0.0.2, ::1 and 10.0.2.15, refusals on closed ports, IPv4 and IPv6-only listeners on one port, ping to 127.0.0.1, 10.0.2.15 and ::1, lo in ifconfig and ip addr")
    g.app("ckgaps.app signalfd", "signalfd")
    results.append("signalfd4 with SFD_NONBLOCK/SFD_CLOEXEC, poll and epoll readiness, kill/timer/SIGCHLD records, blocking read, mask change")
    g.app("ckgaps.app cwd", "cwd")
    g.app("sudo -u alice ckgaps.app cwd", "cwd")
    results.append("relative chdir, fchdir, search and write permission and the *at calls for root and a user")
    g.app("ckids.app groups", "groups")
    results.append("supplementary groups grant group permission")
    g.app("sudo -u alice ckhome.app home", "home")
    results.append("an app with the home permission can stat /home and mkdir -p through it; /home still cannot be listed")
    g.app("ckgaps.app exec", "exec")
    g.app("ckgaps.app script", "script")
    g.run("printf '#!/bin/sh\\necho \"top $0 $# $2\"\\n' > /tmp/kgtop.sh; chmod 755 /tmp/kgtop.sh; /tmp/kgtop.sh a b", "top /tmp/kgtop.sh 2 b", "a #!/bin/sh script typed at the shell runs with its arguments")
    g.run("sh /tmp/kgtop.sh x y; rm /tmp/kgtop.sh", "top /tmp/kgtop.sh 2 y", "sh FILE ARGS at the shell runs the script")
    results.append("sh -c exec keeps the process id and descriptors, takes < >> 2>&1, falls back for shell commands; exec /bin/sh -s answers os:cmd; ( list ) groups")
    g.app(f"ckgaps.app line {LONG_LINE}", "line")
    start = len(g.out)
    line = "echo " + "x" * LONG_LINE + " | wc -c"
    for at in range(0, len(line), 64):
        g.write(line[at : at + 64])
        time.sleep(0.02)
    g.write("\r")
    if not g.pump(f"\r\n{LONG_LINE + 1}\r\n", 20, start):
        g.fail(f"a {len(line)}-character line on the serial console did not run")
    g.pump(PROMPT, 10, len(g.out) - 20)
    results.append(f"{len(line)}-character command lines on the serial console and a pty")


def long_timers(g, results):
    text = g.app(f"ckgaps.app timers {TIMER_SECONDS} 6", "timers", TIMER_SECONDS + 30)
    took = re.search(r"futex (\d+) ms, epoll (\d+) ms, nanosleep (\d+) ms, (\d+) short waits", text)
    results.append(f"{TIMER_SECONDS} s futex, epoll_wait and nanosleep waits ended on time ({took.group(1)}/{took.group(2)}/{took.group(3)} ms) beside {took.group(4)} short waits")


def offline(g, results):
    text = g.run("ifconfig", PROMPT, "ifconfig failed")
    if "lo: flags=<UP,LOOPBACK,RUNNING>" not in text or "eth0" in text:
        g.fail("ifconfig without a network device should show lo only")
    g.run("ping -c 1 127.0.0.1", "1 packets transmitted, 1 received", "ping to 127.0.0.1 failed without a network device")
    g.app("ckgaps.app loop", "loop")
    results.append("loopback TCP and UDP with no network device")
    size, _ = ramfs_size_kib(g.run("df", PROMPT, "df failed"))
    if size <= 64 * 1024:
        g.fail(f"df shows the in-memory store at {size} KiB, not more than 64 MiB on a 2 GiB machine")
    g.run("ckgaps.app fill /tmp/kgbig 96", "fill: wrote 96 MiB", "96 MiB did not fit in /tmp", 60)
    _, used = ramfs_size_kib(g.run("df", PROMPT, "df failed"))
    if used < 96 * 1024:
        g.fail(f"df shows {used} KiB used after writing 96 MiB")
    g.run("rm /tmp/kgbig; echo removed", "removed", "rm failed")
    results.append(f"the in-memory store holds {size >> 10} MiB on 2 GiB (df) and took a 96 MiB file")


def main():
    qemu = sys.argv[1:]
    results = []
    boot("network", qemu, networked, results)
    boot("timers", qemu, long_timers, results)
    boot("offline", without_network(qemu), offline, results)
    print("\n" + "\n".join(f"  {r}" for r in results))
    print("\nPASS: loopback, signalfd, relative chdir, /home for sandboxed apps, long timers, sh exec, ramfs size, long command lines")
    return 0


if __name__ == "__main__":
    sys.exit(main())
