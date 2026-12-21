#!/usr/bin/env python3
"""A /dev/net/tun tunnel, answered by a program inside the tunnel.

The guest runs `ctun.app` as a launchd job: a layer-3 interface `wg1` at
192.168.99.1/24 whose peer is the same program. Everything below goes through
the tunnel device: an ICMP echo answered by ctun, an HTTP page served by ctun,
the interface in `ifconfig`, `ip route` and `netstat -r`, a pf rule that blocks
the tunnel by name, and the removal of the whole interface when the job is
booted out. Then the refusals: a normal user, and root without the `network`
permission, may neither open the tunnel device nor write the socket directory;
root with it may write that directory and nothing else under /var/run.
"""
import os
import select
import socket
import subprocess
import sys
import tempfile
import time

SLOW = int(os.environ.get("BRAMBLE_SLOW", "1"))
ISA_EXIT = int(os.environ.get("BRAMBLE_ISA_EXIT", "0"))
PROMPT = "root@bramble:~# "
TIMEOUT = 240 * SLOW
LOG = "/tmp/ctun.log"
PLIST = "/tmp/com.test.ctun.plist"
ADDR = "192.168.99.1"
PEER = "192.168.99.2"
HTTP_PORT = 8080


def secs(n):
    return n * SLOW


class Guest:
    def __init__(self, qemu):
        self.dir = tempfile.mkdtemp(prefix="bramble-tun-")
        self.mon_path = os.path.join(self.dir, "monitor")
        cmd = qemu + ["-monitor", f"unix:{self.mon_path},server,nowait"]
        self.proc = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        self.out = b""
        self.deadline = time.time() + TIMEOUT
        self.mon = None

    def pump(self, until, seconds, since=0):
        end = min(self.deadline, time.time() + seconds)
        while time.time() < end:
            if until is not None and until.encode() in self.out[since:]:
                return True
            r, _, _ = select.select([self.proc.stdout], [], [], 0.05)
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

    def run(self, command, expect, why, seconds=20):
        start = len(self.out)
        self.write(command + "\r")
        if not self.pump(expect, secs(seconds), start):
            self.fail(why)
        found = self.out.index(expect.encode(), start) + len(expect)
        if expect != PROMPT and not self.pump(PROMPT, secs(seconds), found):
            self.fail(f"no prompt after: {why}")
        return self.out[start:].decode(errors="replace")

    def until(self, command, expect, why, seconds=15):
        end = time.time() + secs(seconds)
        while time.time() < end:
            if expect in self.run(command, PROMPT, why):
                return
            time.sleep(0.5)
        self.fail(why)

    def login(self):
        if not self.pump("bramble login: ", 60):
            self.fail("kernel did not reach the login prompt")
        time.sleep(0.3)
        self.write("root\r")
        if not self.pump("Password: ", 10):
            self.fail("no password prompt")
        self.write("root\r")
        if not self.pump(PROMPT, 20):
            self.fail("root could not log in over the serial line")

    def monitor(self, line):
        if self.mon is None:
            self.mon = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            self.mon.connect(self.mon_path)
        self.mon.sendall(line.encode() + b"\n")
        time.sleep(0.2)

    def finish(self):
        start = len(self.out)
        self.write("poweroff\r")
        if not self.pump("input test: done", 30, start):
            self.fail("poweroff did not end the test")
        self.proc.wait(timeout=30)
        self.pump(None, 1)
        if self.proc.returncode != ISA_EXIT:
            self.fail(f"kernel exited with {self.proc.returncode}, expected {ISA_EXIT}")

    def close(self):
        if self.mon:
            self.mon.close()
        if self.proc.poll() is None:
            self.proc.kill()


PLIST_XML = (
    '<?xml version="1.0" encoding="UTF-8"?>'
    '<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">'
    '<plist version="1.0"><dict>'
    "<key>Label</key><string>com.test.ctun</string>"
    "<key>ProgramArguments</key><array>"
    f"<string>/Applications/ctun.app</string><string>wg1</string><string>{ADDR}/24</string>"
    f"<string>192.168.99.0/24</string><string>--seconds</string><string>240</string>"
    f"<string>--tcp</string><string>{HTTP_PORT}</string>"
    "</array>"
    "<key>RunAtLoad</key><true/>"
    f"<key>StandardOutPath</key><string>{LOG}</string>"
    f"<key>StandardErrorPath</key><string>{LOG}</string>"
    "</dict></plist>"
)


def main():
    qemu = sys.argv[1:]
    g = Guest(qemu)
    try:
        g.login()
        text = g.run("ifconfig", PROMPT, "ifconfig failed")
        if "eth0" not in text:
            g.fail(f"no eth0 at boot: {text!r}")
        if "tun" in text:
            g.fail(f"a tunnel exists before anything asked for one: {text!r}")
        text = g.run("netstat -r", PROMPT, "netstat -r failed")
        if "UG" not in text:
            g.fail(f"no default route before the tunnel: {text!r}")

        # only root may hold a tunnel
        text = g.run(f"ctun.app wg9 10.66.0.1/24 --drop 1234 --seconds 1; echo code=$?", "code=", "the tunnel open as a normal user did not report")
        if "Permission denied" not in text or "code=0" in text:
            g.fail(f"a normal user opened a tunnel: {text!r}")

        # root alone is not enough: the right to the network must come with it,
        # and even that right buys nothing outside /var/run/wireguard
        text = g.run("ctun0.app wg9 10.66.0.1/24 --seconds 1; echo code=$?", "code=", "the root app without the network did not report")
        if "Permission denied" not in text or "code=0" in text:
            g.fail(f"root without the network opened a tunnel: {text!r}")
        for path in ("/var/run/x", "/var/run/wireguard/x"):
            text = g.run(f"ctun0.app --touch {path}; echo code=$?", "code=", f"root without the network did not report on {path}")
            if "Permission denied" not in text or "code=0" in text:
                g.fail(f"root without the network wrote {path}: {text!r}")
        text = g.run("ctun.app --touch /var/run/wireguard/x; echo code=$?", "code=", "root with the network did not report")
        if "wrote /var/run/wireguard/x" not in text or "code=1" in text:
            g.fail(f"root with the network could not use /var/run/wireguard: {text!r}")
        text = g.run("ctun.app --touch /var/run/x; echo code=$?", "code=", "root with the network did not report on /var/run/x")
        if "Permission denied" not in text or "code=0" in text:
            g.fail(f"the network right let a file into /var/run/x: {text!r}")

        g.run(f"printf '%s\\n' '{PLIST_XML}' > {PLIST}", PROMPT, "could not write the job")
        g.run("rm -f " + LOG, PROMPT, "could not clear the log")
        g.run("launchctl bootstrap system " + PLIST, PROMPT, "the tunnel job did not bootstrap", 30)
        g.until(f"cat {LOG}", "attached", "the tunnel job never attached its interface", 60)

        text = g.run("ifconfig wg1", PROMPT, "ifconfig wg1 failed")
        for want in ("POINTOPOINT", "mtu 1420", f"inet {ADDR}"):
            if want not in text:
                g.fail(f"ifconfig wg1 lacks {want!r}: {text!r}")
        if "tun /dev/net/tun" not in text:
            g.fail(f"ifconfig wg1 does not say where the interface came from: {text!r}")

        text = g.run("netstat -r", PROMPT, "netstat -r failed")
        if "192.168.99.0/24" not in text or "wg1" not in text:
            g.fail(f"netstat -r has no tunnel route: {text!r}")
        text = g.run("ip route", PROMPT, "ip route failed")
        if f"192.168.99.0/24 dev wg1" not in text.replace("\r", ""):
            g.fail(f"ip route has no tunnel route: {text!r}")

        text = g.run(f"ping -c 3 {PEER}", PROMPT, "ping through the tunnel failed", 40)
        if "3 received" not in text:
            g.fail(f"no answers through the tunnel: {text!r}")
        text = g.run(f"ping -s 1392 -c 1 {PEER}", PROMPT, "a full-MTU ping through the tunnel failed", 40)
        if "1 received" not in text:
            g.fail(f"a full-MTU packet did not survive the tunnel: {text!r}")

        text = g.run(f"wget -q -O - http://{PEER}:{HTTP_PORT}/; echo code=$?", PROMPT, "wget through the tunnel failed", 40)
        if "hello through tun" not in text or "code=0" not in text:
            g.fail(f"no page through the tunnel: {text!r}")

        # the firewall knows the tunnel by name
        g.run("printf 'block in quick on wg1 all\\npass in all\\npass out all no state\\n' | pfctl -f -; pfctl -e", PROMPT, "could not raise the firewall", 30)
        text = g.run(f"ping -c 2 {PEER}", PROMPT, "ping with the tunnel blocked did not finish", 40)
        if "0 received" not in text:
            g.fail(f"pf did not block the tunnel by name: {text!r}")
        g.run("pfctl -d", PROMPT, "could not lower the firewall", 30)
        text = g.run(f"ping -c 2 {PEER}", PROMPT, "ping after the firewall did not finish", 40)
        if "2 received" not in text:
            g.fail(f"the tunnel did not recover when pf went off: {text!r}")

        # one packet past the MTU is refused as EMSGSIZE, whole
        text = g.run("ctun.app wg8 10.88.0.1/24 --seconds 1 --oversize; echo code=$?", "code=", "the oversize write did not report", 30)
        if "EMSGSIZE" not in text or "code=1" in text:
            g.fail(f"a write past the MTU did not answer EMSGSIZE: {text!r}")

        # ---- the second review, points 1 and 7 ----
        # Two more tunnels: one ::/0, one a /64. The longer prefix must own
        # its addresses even while a ::/0 stands over the rest of the world,
        # and the physical card must see neither.
        lines = []

        def report(name, ok, detail):
            lines.append(f"{name}: {'PASS' if ok else 'FAIL'}: {detail}")

        def counters(iface):
            text = g.run("netstat -i", PROMPT, "netstat -i did not answer", 20)
            for line in text.splitlines():
                w = line.split()
                if w and w[0] == iface:
                    return int(w[2]), int(w[4])
            return 0, 0

        def tunnel_job(label, binary_args):
            plist = f"/tmp/{label}.plist"
            body = (
                '<?xml version="1.0" encoding="UTF-8"?>'
                '<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">'
                '<plist version="1.0"><dict>'
                f"<key>Label</key><string>{label}</string>"
                "<key>ProgramArguments</key><array>"
                + "".join(f"<string>{a}</string>" for a in binary_args)
                + "</array><key>RunAtLoad</key><true/></dict></plist>"
            )
            g.run(f"printf '%s\\n' '{body}' > {plist}; launchctl bootstrap system {plist}; echo code=$?", "code=", f"the job {label} did not start", 20)

        tunnel_job("com.test.ct6", ["/Applications/ctun.app", "wg6", "10.66.1.1/24", "--addr6", "fd66::1/64", "--route6", "::/0", "--seconds", "60"])
        tunnel_job("com.test.ct7", ["/Applications/ctun.app", "wg7", "10.67.1.1/24", "--addr6", "2001:db8:fe::1/64", "--route6", "2001:db8:fe::/64", "--seconds", "60"])
        g.until("ifconfig wg6", "fd66::1", "the ::/0 tunnel did not take its address")
        g.until("ifconfig wg7", "2001:db8:fe::1", "the /64 tunnel did not take its address")
        e0, w60, w70 = counters("eth0"), counters("wg6"), counters("wg7")
        g.run("ping6 -c 1 2001:db8:fe::9", PROMPT, "the /64 ping6 did not finish", 30)
        e1, w61, w71 = counters("eth0"), counters("wg6"), counters("wg7")
        report(
            "point 1b: a /64 route wins over the ::/0 of another tunnel",
            w71[1] - w70[1] >= 1 and w61[1] == w60[1] and e1[1] == e0[1],
            f"eth0 tx {e1[1] - e0[1]}, wg6 tx {w61[1] - w60[1]}, wg7 tx {w71[1] - w70[1]}",
        )
        e0, w60, w70 = counters("eth0"), counters("wg6"), counters("wg7")
        g.run("ping6 -c 1 2003::5", PROMPT, "the global ping6 did not finish", 30)
        e1, w61, w71 = counters("eth0"), counters("wg6"), counters("wg7")
        report(
            "point 1b: the ::/0 tunnel takes every other global address",
            w61[1] - w60[1] >= 1 and w71[1] == w70[1] and e1[1] == e0[1],
            f"eth0 tx {e1[1] - e0[1]}, wg6 tx {w61[1] - w60[1]}, wg7 tx {w71[1] - w70[1]}",
        )
        g.run("launchctl bootout system/com.test.ct6; launchctl bootout system/com.test.ct7; echo code=$?", "code=", "the test tunnels would not go away", 30)

        # Point 7 is a question, not an assertion: what does a symbolic link
        # inside the socket directory do to the rule that keeps it root-only?
        g.run("ln -s /etc /var/run/wireguard/evil; echo code=$?", "code=", "the link could not be made", 15)
        text = g.run("ctun.app --touch /var/run/wireguard/evil/probe7; echo code=$?", "code=", "the write through the link did not report", 20)
        touched = "\ncode=0" in text
        text = g.run("ls /etc; echo code=$?", "code=", "the etc listing did not answer", 15)
        leaked = "probe7" in text
        report(
            "point 7: a symlink from /var/run/wireguard to /etc",
            not leaked,
            f"write allowed={touched}, file landed in /etc={leaked}",
        )
        g.run("rm -f /etc/probe7 /var/run/wireguard/evil; echo code=$?", "code=", "the probe was not cleaned", 15)

        bad = [l for l in lines if ": FAIL" in l]
        for l in lines:
            print("REVIEW2 " + l)
        if bad:
            g.fail(f"{len(bad)} of {len(lines)} second-review kernel lines failed")

        # three pings through the tunnel are three sent and three received,
        # not six of one: the counters count a packet once, on one side
        def counters():
            text = g.run("netstat -i", PROMPT, "netstat -i did not answer", 20)
            for l in text.splitlines():
                w = l.split()
                if w and w[0] == "wg1":
                    return int(w[2]), int(w[4])
            g.fail("wg1 is not in netstat -i")

        rx0, tx0 = counters()
        g.run(f"ping -c 3 {PEER}", PROMPT, "the counting ping did not finish", 40)
        rx1, tx1 = counters()
        # One packet more than the three may pass between the two reads: the
        # kernel's own group report on a fresh interface. What must not happen
        # is an echo counted twice, which is what a loose upper bound forbids.
        if rx1 - rx0 != 3 or tx1 - tx0 not in (3, 4):
            g.fail(f"three pings counted as {rx1 - rx0} received and {tx1 - tx0} sent")

        # one holder per name
        text = g.run(f"ctun.app wg1 {ADDR}/24 --seconds 1; echo code=$?", "code=", "the second holder did not report", 30)
        if "busy" not in text:
            g.fail(f"a second holder of the same tunnel was not refused: {text!r}")

        # booting the job away takes the interface with it
        g.run("launchctl bootout system/com.test.ctun", PROMPT, "the tunnel job did not boot out", 40)
        g.until("ifconfig wg1", "device not found", "the interface outlived the fd that owned it", 40)
        text = g.run(f"ping -c 1 {PEER}; echo code=$?", "code=", "ping after the tunnel died did not finish", 40)
        if "1 received" in text or "code=0" in text:
            g.fail(f"the stack still sends through a dead tunnel: {text!r}")
        text = g.run("ctun.app wg7 10.77.0.1/24 --seconds 1 --no-ping; echo code=$?", "code=", "a new tunnel after the old one failed", 30)
        if "code=0" not in text:
            g.fail(f"a tunnel could not be opened after the first was gone: {text!r}")

        g.finish()
    finally:
        g.close()
    print("\nPASS: /dev/net/tun with TUNSETIFF, a layer-3 interface with addresses, routes and MTU, ping and HTTP through the tunnel, ifconfig / ip route / netstat -r, pf on the tunnel by name, root-only open, one holder per name, the interface gone with its fd, longest prefix over ::/0 in the second family, and no writing through a link out of the socket directory")
    return 0


if __name__ == "__main__":
    sys.exit(main())
