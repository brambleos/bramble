#!/usr/bin/env python3
import os
import re
import select
import shlex
import shutil
import socket
import socketserver
import struct
import subprocess
import sys
import tempfile
import threading
import time

# One factor for every budget in this script: the emulated x86 boots and runs
# several times slower than the Pi's emulator, and scripts/wyse-run.py sets the
# factor in the environment. On the Pi the variable is absent and every budget
# keeps its Pi value. `secs` is the single place a budget is read.
SLOW = int(os.environ.get("BRAMBLE_SLOW", "1"))
LIMIT = 85 * SLOW
# The isa-debug-exit port reports a kernel exit code c as the QEMU status
# (c << 1) | 1, not c: the Wyse runs of this script pass the status that means
# a clean end, and a clean end on the Pi stays 0.
ISA_EXIT = int(os.environ.get("BRAMBLE_ISA_EXIT", "0"))
PROMPT = "root@bramble:~# "
SLAAC = "fec0::5054:ff:fe12:3456"
GUEST_MAC = bytes.fromhex("525400123456")
GUEST_ID = bytes.fromhex("505400fffe123456")
PEER_MAC = bytes.fromhex("020000000001")
PEER4 = socket.inet_aton("192.0.2.1")
GUEST4 = socket.inet_aton("192.0.2.10")
PEER6 = socket.inet_pton(socket.AF_INET6, "fe80::1")
PREFIX = socket.inet_pton(socket.AF_INET6, "2001:db8:1::")
GUEST6 = PREFIX[:8] + GUEST_ID
FAR6 = socket.inet_pton(socket.AF_INET6, "2001:db8:1::99")
WIDTH, HEIGHT = 1280, 720
START = 2048
SECTORS = 262144
NAMES = {" ": "spc", "-": "minus", ".": "dot", "\n": "ret", "\t": "tab", "/": "slash"}
SYN, RST, ACK = 2, 4, 16
EXTRA = 'pass in proto tcp to port 2323 keep state label "custom"'


def secs(seconds):
    """One budget in Pi seconds, multiplied once for the machine it runs on."""
    return seconds * SLOW


class Guest:
    def __init__(self, qemu, limit=LIMIT):
        self.dir = tempfile.mkdtemp(prefix="bramble-fw-")
        self.mon_path = os.path.join(self.dir, "monitor")
        cmd = qemu + ["-monitor", f"unix:{self.mon_path},server,nowait"]
        self.proc = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        self.out = b""
        self.mark = 0
        self.deadline = time.time() + limit
        self.mon = None
        self.pos = (WIDTH // 2, HEIGHT // 2)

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

    def expect(self, text, why, seconds=30):
        if not self.pump(text, secs(seconds), self.mark):
            self.fail(f"{why} (no {text!r})")
        self.mark = self.out.index(text.encode(), self.mark) + len(text)

    def last(self, pattern):
        found = re.findall(pattern.encode(), self.out)
        if not found:
            self.fail(f"no {pattern!r} in the output")
        return found[-1]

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
        self.mark = len(self.out)
        return self.out[start:].decode(errors="replace")

    def until(self, command, expect, why, seconds=20):
        end = time.time() + secs(seconds)
        while time.time() < end:
            if expect in self.run(command, PROMPT, why):
                return
            time.sleep(0.5)
        self.fail(why)

    def login(self):
        if not self.pump("bramble login: ", 60, self.mark):
            self.fail("the kernel did not reach the login prompt")
        time.sleep(0.3)
        self.write("root\r")
        if not self.pump("Password: ", 10, self.mark):
            self.fail("no password prompt")
        self.write("root\r")
        if not self.pump(PROMPT, 10, self.mark):
            self.fail("root could not log in over the serial line")
        self.mark = len(self.out)

    def monitor(self, line, wait=0.2):
        if self.mon is None:
            for _ in range(50):
                try:
                    self.mon = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
                    self.mon.connect(self.mon_path)
                    break
                except OSError:
                    time.sleep(0.1)
        self.mon.sendall(line.encode() + b"\n")
        self.pump(None, wait)

    def type(self, text):
        for c in text:
            self.monitor(f"sendkey {NAMES.get(c, c)}", 0.05)

    def click(self, x, y):
        self.monitor(f"mouse_move {x - self.pos[0]} {y - self.pos[1]}", 0.3)
        self.pos = (x, y)
        self.monitor("mouse_button 1", 0.1)
        self.monitor("mouse_button 0", 0.5)

    def finish(self):
        start = len(self.out)
        self.write("poweroff\r")
        if not self.pump("input test: done", 20, start):
            self.fail("poweroff did not end the test")
        self.proc.wait(timeout=20)
        self.pump(None, 1)
        want = ISA_EXIT
        if self.proc.returncode != want:
            self.fail(f"the kernel exited with {self.proc.returncode}, expected {want}")

    def close(self):
        if self.mon:
            self.mon.close()
        if self.proc.poll() is None:
            self.proc.kill()
            self.proc.wait()
        shutil.rmtree(self.dir, ignore_errors=True)


class Greet(socketserver.BaseRequestHandler):
    def handle(self):
        self.request.sendall(b"host hello\n")


class Pong(socketserver.BaseRequestHandler):
    def handle(self):
        data, sock = self.request
        sock.sendto(b"pong\n", self.client_address)


def services():
    def six(base):
        return type("Six", (base,), {"address_family": socket.AF_INET6, "daemon_threads": True, "allow_reuse_address": True})

    made = [
        socketserver.ThreadingTCPServer(("127.0.0.1", 0), Greet),
        socketserver.ThreadingUDPServer(("127.0.0.1", 0), Pong),
        six(socketserver.ThreadingTCPServer)(("::1", 0), Greet),
        six(socketserver.ThreadingUDPServer)(("::1", 0), Pong),
    ]
    for s in made:
        threading.Thread(target=s.serve_forever, daemon=True).start()
    return made, [s.server_address[1] for s in made]


def free_port(kind=socket.SOCK_STREAM):
    with socket.socket(socket.AF_INET, kind) as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def probe(port, wait=2.0):
    try:
        s = socket.create_connection(("127.0.0.1", port), timeout=wait)
    except ConnectionRefusedError:
        return "refused"
    except OSError:
        return "silent"
    s.settimeout(wait)
    try:
        data = s.recv(64)
    except socket.timeout:
        return "silent"
    except OSError:
        return "refused"
    finally:
        s.close()
    return f"open: {data.decode(errors='replace').strip()}" if data else "refused"


def udp_probe(port, wait=1.5):
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as s:
        s.settimeout(wait)
        s.sendto(b"ping\n", ("127.0.0.1", port))
        try:
            return f"reply: {s.recv(64).decode(errors='replace').strip()}"
        except OSError:
            return "no reply"


def expect_ports(g, fwd, want, why):
    for port, result in want.items():
        got = udp_probe(fwd[port]) if isinstance(port, str) else probe(fwd[port])
        if not got.startswith(result):
            g.fail(f"{why}: port {port} was {got!r}, expected {result!r}")
        print(f"\n[fw-test] {why}: port {port} {got}")


def forwards(qemu, fwd):
    rules = "".join(f",hostfwd={'udp' if isinstance(p, str) else 'tcp'}:127.0.0.1:{h}-:{str(p).strip('u')}" for p, h in fwd.items())
    return [a + f",ipv4=on,ipv6=on{rules}" if a.startswith("user,id=n0") else a for a in qemu]


def settings_session(qemu, ports):
    tcp4, udp4, tcp6, udp6 = ports
    fwd = {22: free_port(), 2323: free_port(), 2424: free_port(), "u5300": free_port(socket.SOCK_DGRAM)}
    g = Guest(forwards(qemu, fwd))
    try:
        g.login()
        g.until("ip -6 addr", f"{SLAAC}/64 scope site dynamic\r\n", "no SLAAC address")
        g.run("fwtest.app serve 22 2323 -u 5300", "fwtest: serving 22 2323 udp 5300", "the test server did not start")
        g.run("socketfilterfw --getglobalstate", "Firewall is disabled. (State = 0)", "the firewall was not off by default")
        g.run("pfctl -si", "Status: Disabled", "pfctl -si did not show the filter off")
        expect_ports(g, fwd, {22: "open: fwtest 22", 2323: "open: fwtest 2323", 2424: "refused", "u5300": "reply: fwtest 5300"}, "firewall off")
        g.run("socketfilterfw --setglobalstate on", "Firewall is enabled. (State = 1)", "the firewall did not turn on")
        g.run("pfctl -si", "Status: Enabled for 0 days", "pfctl -si did not show the filter on")
        expect_ports(g, fwd, {22: "open: fwtest 22", 2323: "refused", 2424: "refused", "u5300": "no reply"}, "firewall on")
        g.run("socketfilterfw --listapps", "Remote Login (SSH) (sshd, TCP 22)", "--listapps did not list sshd")
        g.run(f"fwtest.app connect 10.0.2.2 {tcp4}", "open: host hello", "an outgoing IPv4 connection failed with the firewall on")
        g.run(f"fwtest.app connect fec0::2 {tcp6}", "open: host hello", "an outgoing IPv6 connection failed with the firewall on")
        g.run(f"fwtest.app udp 10.0.2.2 {udp4}", "reply: pong", "the reply to outgoing IPv4 UDP was blocked")
        g.run(f"fwtest.app udp fec0::2 {udp6}", "reply: pong", "the reply to outgoing IPv6 UDP was blocked")
        g.run("ping -c 1 10.0.2.2", "1 packets transmitted, 1 received", "ping replies were blocked")
        g.run("ping6 -c 1 fec0::2", "1 packets transmitted, 1 received", "ping6 replies were blocked")
        states = g.run("pfctl -ss", PROMPT, "pfctl -ss failed")
        for want in [f"-> 10.0.2.2:{tcp4}       ", f"-> 10.0.2.2:{udp4}       ", f"all udp {SLAAC}[", f"-> fec0::2[{udp6}]", f"-> fec0::2[{tcp6}]", "all icmp 10.0.2.15:", "-> 10.0.2.2:", f"all icmp6 {SLAAC}[", "all tcp 10.0.2.15:22 <- 10.0.2.2:"]:
            if want not in states:
                g.fail(f"pfctl -ss did not show {want!r}")
        g.run("socketfilterfw --setstealthmode on", "Firewall stealth mode is on", "stealth mode did not turn on")
        expect_ports(g, fwd, {22: "open: fwtest 22", 2323: "silent", 2424: "silent", "u5300": "no reply"}, "stealth mode")
        g.run("socketfilterfw --add 2424/tcp", "2424/tcp added to the firewall", "--add failed")
        expect_ports(g, fwd, {2424: "silent"}, "stealth mode, allowed but closed")
        g.run("socketfilterfw --setstealthmode off", "Firewall stealth mode is off", "stealth mode did not turn off")
        expect_ports(g, fwd, {2424: "refused"}, "allowed but closed")
        g.run("socketfilterfw --setblockall on", "Firewall has block all state set to enabled.", "block all did not turn on")
        expect_ports(g, fwd, {22: "refused", 2323: "refused"}, "block all")
        g.run("socketfilterfw --setstealthmode on", "Firewall stealth mode is on", "stealth mode did not turn on")
        expect_ports(g, fwd, {22: "silent"}, "block all and stealth mode")
        g.run(f"fwtest.app connect 10.0.2.2 {tcp4}", "open: host hello", "an outgoing connection failed in block-all stealth mode")
        g.monitor("set_link n0 off")
        g.until("ip link", "state DOWN", "the link going down was not noticed")
        start = len(g.out)
        g.monitor("set_link n0 on")
# The `dhcp:` exchange lines went to the kernel log only (a retry every few
        # seconds scrolled the login prompt on a real screen), so the proof the
        # acknowledgement got through is the lease line the kernel prints on success.
        if not g.pump("net: eth0 leased", secs(20), start):
            g.fail("DHCP did not get through the firewall in block-all stealth mode")
        g.until("ip -6 addr", f"{SLAAC}/64 scope site dynamic\r\n", "router advertisements did not get through the firewall")
        g.run("ping6 -c 1 fec0::2", "1 packets transmitted, 1 received", "neighbour discovery did not get through the firewall")
        g.run("socketfilterfw --setglobalstate off", "Firewall is disabled. (State = 0)", "the firewall did not turn off")
        expect_ports(g, fwd, {22: "open: fwtest 22", 2323: "open: fwtest 2323", 2424: "refused", "u5300": "reply: fwtest 5300"}, "firewall off again")
        g.run("pfctl -si", "Status: Disabled", "pfctl -si did not show the filter off")
        g.finish()
    finally:
        g.close()


RULES = [
    "set block-policy drop",
    "block in all",
    "pass in proto tcp to port 2323 keep state (max-src-conn-rate 3/30)",
    "pass in log proto tcp to port 2400:2500",
    "block return in quick proto tcp to port 2450",
    "pass out all keep state",
]

SHOWN = [
    "block drop in all",
    "pass in proto tcp from any to any port = 2323 flags S/SA keep state (max-src-conn-rate 3/30)",
    "pass in log proto tcp from any to any port 2400:2500 flags S/SA keep state",
    "block return in quick proto tcp from any to any port = 2450",
    "pass out all flags S/SA keep state",
]


def pfctl_session(qemu, ports):
    tcp4, udp4, tcp6, udp6 = ports
    fwd = {2323: free_port(), 2424: free_port(), 2450: free_port(), 2600: free_port()}
    g = Guest(forwards(qemu, fwd))
    try:
        g.login()
        g.run("fwtest.app serve 2323 2600", "fwtest: serving 2323 2600", "the test server did not start")
        g.run("pfctl -sr", 'anchor "com.bramble.firewall" all {', "the rules from /etc/pf.conf were not loaded at boot")
        g.run("printf '%s\\n' " + " ".join(shlex.quote(r) for r in RULES) + " > /tmp/test.conf", PROMPT, "could not write the rules")
        g.run("pfctl -nf /tmp/test.conf; echo checked=$?", "checked=0", "pfctl -n did not accept the rules")
        g.run("pfctl -e -f /tmp/test.conf", "pf enabled", "pfctl -e -f did not load and enable")
        shown = g.run("pfctl -sr", PROMPT, "pfctl -sr failed")
        for want in SHOWN:
            if want + "\r\n" not in shown:
                g.fail(f"pfctl -sr did not show {want!r}")
        g.run("pfctl -e; echo again=$?", "pfctl: pf already enabled", "a second pfctl -e did not say pf was on")
        expect_ports(g, fwd, {2323: "open: fwtest 2323", 2424: "refused", 2450: "refused", 2600: "silent"}, "custom rules")
        expect_ports(g, fwd, {2323: "open: fwtest 2323"}, "custom rules, second connection")
        expect_ports(g, fwd, {2323: "open: fwtest 2323"}, "custom rules, third connection")
        expect_ports(g, fwd, {2323: "silent"}, "max-src-conn-rate 3/30, fourth connection")
        if not re.search(r"src-limit +1 ", g.run("pfctl -si", PROMPT, "pfctl -si failed")):
            g.fail("pfctl -si did not count the rate limit")
        g.run("dmesg > /tmp/kernel.log", PROMPT, "dmesg failed")
        if not re.search(r"pf: rule 2/0\(match\): pass in on eth0: 10\.0\.2\.2\.\d+ > 10\.0\.2\.15\.2424: tcp S\r\n", g.run("grep 'pf: rule' /tmp/kernel.log", ": tcp S", "a log rule did not write to the kernel log")):
            g.fail("a log rule did not write the packet to the kernel log")
        verbose = g.run("pfctl -vsr", PROMPT, "pfctl -vsr failed")
        if "  [ Evaluations: " not in verbose or "States: " not in verbose:
            g.fail("pfctl -vsr did not show counters")
        g.run("printf 'block in all\\npass out all no state\\n' | pfctl -f -", PROMPT, "pfctl -f - failed")
        g.run(f"fwtest.app connect 10.0.2.2 {tcp4} 1500", "timed out", "replies got in although the rule keeps no state")
        g.run("printf 'block in all\\npass out all keep state\\n' > /tmp/state.conf", PROMPT, "could not write the rules")
        g.run("pfctl -f /tmp/state.conf", PROMPT, "pfctl -f failed")
        g.run(f"fwtest.app connect 10.0.2.2 {tcp4}", "open: host hello", "keep state did not let replies in")
        g.run(f"fwtest.app connect fec0::2 {tcp6}", "open: host hello", "keep state did not let IPv6 replies in")
        g.run("printf 'pass in all\\nfrobnicate\\n' > /tmp/bad.conf", PROMPT, "could not write the bad rules")
        g.run("pfctl -f /tmp/bad.conf; echo bad=$?", "pfctl: Syntax error in config file: pf rules not loaded", "a bad file was not refused")
        if "/tmp/bad.conf:2: syntax error near 'frobnicate'" not in g.out.decode(errors="replace"):
            g.fail("the error did not name the line")
        g.run("pfctl -sr", "pass out all flags S/SA keep state", "a bad file replaced the rules")
        g.run("printf 'alicepass1\\nalicepass1\\n' | adduser alice", "uid 1000", "adduser failed")
        g.run("sudo -u alice pfctl -sr", "pfctl: must be root", "a normal user could use pfctl")
        g.run("sudo -u alice socketfilterfw --setglobalstate off", "socketfilterfw: must be root to change the firewall", "a normal user could change the firewall")
        g.run("sudo -u alice socketfilterfw --getglobalstate", "Firewall is enabled. (State = 1)", "a normal user could not read the firewall state")
        g.run("pfctl -F states", " states cleared", "pfctl -F states failed")
        g.run("pfctl -z", "pf: statistics cleared", "pfctl -z failed")
        g.run("pfctl -d", "pf disabled", "pfctl -d failed")
        g.run("pfctl -d; echo again=$?", "pfctl: pf not enabled", "a second pfctl -d did not say pf was off")
        expect_ports(g, fwd, {2600: "open: fwtest 2600", 2424: "refused"}, "pfctl -d")
        g.finish()
    finally:
        g.close()


def checksum(data):
    if len(data) % 2:
        data += b"\0"
    acc = sum(struct.unpack(f">{len(data) // 2}H", data))
    while acc >> 16:
        acc = (acc & 0xFFFF) + (acc >> 16)
    return ~acc & 0xFFFF


def with_sum(body, at, pseudo):
    c = checksum(pseudo + body[:at] + b"\0\0" + body[at + 2:])
    return body[:at] + struct.pack(">H", c) + body[at + 2:]


def frame6(dst_mac, src, dst, proto, body, hops=64):
    at = {58: 2, 6: 16, 17: 6}[proto]
    body = with_sum(body, at, src + dst + struct.pack(">IxxxB", len(body), proto))
    return dst_mac + PEER_MAC + b"\x86\xdd" + struct.pack(">IHBB", 0x60000000, len(body), proto, hops) + src + dst + body


def frame4(src, dst, proto, body):
    if proto in (6, 17):
        body = with_sum(body, 16 if proto == 6 else 6, src + dst + struct.pack(">BBH", 0, proto, len(body)))
    else:
        body = with_sum(body, 2, b"")
    head = struct.pack(">BBHHHBBH", 0x45, 0, 20 + len(body), 1, 0, 64, proto, 0) + src + dst
    head = head[:10] + struct.pack(">H", checksum(head)) + head[12:]
    return GUEST_MAC + PEER_MAC + b"\x08\x00" + head + body


def syn(sport, dport):
    return struct.pack(">HHIIBBHHH", sport, dport, 1000, 0, 5 << 4, SYN, 65535, 0, 0)


def udp(sport, dport, data):
    return struct.pack(">HHHH", sport, dport, 8 + len(data), 0) + data


class Peer(threading.Thread):
    def __init__(self):
        super().__init__(daemon=True)
        self.sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        self.sock.bind(("127.0.0.1", 0))
        self.port = self.sock.getsockname()[1]
        self.qemu_port = free_port(socket.SOCK_DGRAM)
        self.seen = []
        self.lock = threading.Lock()
        self.routing = False

    def send(self, f):
        self.sock.sendto(f, ("127.0.0.1", self.qemu_port))

    def run(self):
        while True:
            try:
                f, _ = self.sock.recvfrom(4096)
            except OSError:
                return
            self.handle(f)

    def handle(self, f):
        kind = f[12:14]
        if kind == b"\x08\x06" and f[38:42] == PEER4:
            reply = f[6:12] + PEER_MAC + b"\x08\x06" + f[14:20] + b"\x00\x02" + PEER_MAC + PEER4 + f[22:28] + f[28:32]
            self.send(reply)
            return
        if kind == b"\x86\xdd":
            p = f[14:]
            length, proto = struct.unpack(">HB", p[4:7])
            src, dst, body = p[8:24], p[24:40], p[40:40 + length]
            if proto == 58 and body[0] == 135 and body[8:24] in (PEER6, FAR6):
                na = bytes([136, 0, 0, 0, 0x60, 0, 0, 0]) + body[8:24] + bytes([2, 1]) + PEER_MAC
                self.send(frame6(f[6:12], body[8:24], src, 58, na, 255))
                return
            if proto == 58 and body[0] == 133:
                if self.routing:
                    self.advertise()
                return
            if checksum(src + dst + struct.pack(">IxxxB", len(body), proto) + body) != 0:
                body = b"bad checksum"
            with self.lock:
                self.seen.append(("6", proto, src, dst, body))
        elif kind == b"\x08\x00":
            p = f[14:]
            ihl = (p[0] & 15) * 4
            body = p[ihl:struct.unpack(">H", p[2:4])[0]]
            pseudo = p[12:20] + struct.pack(">BBH", 0, p[9], len(body)) if p[9] in (6, 17) else b""
            if checksum(p[:ihl]) != 0 or checksum(pseudo + body) != 0:
                body = b"bad checksum"
            with self.lock:
                self.seen.append(("4", p[9], p[12:16], p[16:20], body))

    def advertise(self):
        ra = bytes([134, 0, 0, 0, 64, 0]) + struct.pack(">HII", 1800, 0, 0)
        ra += bytes([1, 1]) + PEER_MAC
        ra += bytes([3, 4, 64, 0xC0]) + struct.pack(">III", 3600, 1800, 0) + PREFIX
        all_nodes = socket.inet_pton(socket.AF_INET6, "ff02::1")
        self.send(frame6(b"\x33\x33\x00\x00\x00\x01", PEER6, all_nodes, 58, ra, 255))

    def ask(self, f, match, wait=1.2):
        with self.lock:
            self.seen.clear()
        self.send(f)
        end = time.time() + wait
        while time.time() < end:
            with self.lock:
                for s in self.seen:
                    if match(s):
                        return s
            time.sleep(0.02)
        return None


def tcp_reply(sport):
    return lambda s: s[1] == 6 and struct.unpack(">H", s[4][2:4])[0] == sport


def flags_of(s):
    if s is None:
        return None
    if struct.unpack(">I", s[4][8:12])[0] != 1001:
        return "wrong ack"
    return s[4][13] & (SYN | RST | ACK)


def raw_session(qemu):
    peer = Peer()
    peer.start()
    net = f"dgram,id=n0,local.type=inet,local.host=127.0.0.1,local.port={peer.qemu_port},remote.type=inet,remote.host=127.0.0.1,remote.port={peer.port}"
    g = Guest([net if a.startswith("user,id=n0") else a for a in qemu])
    seq = [40000]

    def tcp(v6, port):
        seq[0] += 1
        f = frame6(GUEST_MAC, FAR6, GUEST6, 6, syn(seq[0], port)) if v6 else frame4(PEER4, GUEST4, 6, syn(seq[0], port))
        return flags_of(peer.ask(f, tcp_reply(seq[0])))

    def ping(v6):
        seq[0] += 1
        body = struct.pack(">BBHHH", 128 if v6 else 8, 0, 0, seq[0], 1) + b"fw"
        f = frame6(GUEST_MAC, FAR6, GUEST6, 58, body) if v6 else frame4(PEER4, GUEST4, 1, body)
        return peer.ask(f, lambda s: s[1] in (1, 58) and s[4][0] in (0, 129) and struct.unpack(">H", s[4][4:6])[0] == seq[0]) is not None

    def datagram(v6, port):
        seq[0] += 1
        f = frame6(GUEST_MAC, FAR6, GUEST6, 17, udp(seq[0], port, b"ping\n")) if v6 else frame4(PEER4, GUEST4, 17, udp(seq[0], port, b"ping\n"))
        s = peer.ask(f, lambda s: (s[1] == 17 and struct.unpack(">H", s[4][2:4])[0] == seq[0]) or (s[1] in (1, 58) and s[4][0] in (1, 3)))
        if s is None:
            return "nothing"
        if s[1] == 17:
            return "reply"
        return f"icmp {s[4][0]}/{s[4][1]}"

    def check(why, want):
        got = {
            "tcp6 22": tcp(True, 22),
            "tcp6 2323": tcp(True, 2323),
            "tcp4 2424": tcp(False, 2424),
            "ping6": ping(True),
            "ping4": ping(False),
            "udp6 5300": datagram(True, 5300),
            "udp4 5300": datagram(False, 5300),
        }
        names = {None: "nothing", SYN | ACK: "syn-ack", RST | ACK: "rst", RST: "rst"}
        shown = {k: names.get(v, v) if k.startswith("tcp") else v for k, v in got.items()}
        print(f"\n[fw-test] {why}: {shown}")
        for k, v in want.items():
            if shown[k] != v:
                g.fail(f"{why}: {k} gave {shown[k]!r}, expected {v!r}")

    try:
        g.login()
        g.run("ifconfig eth0 192.0.2.10/24 gateway 192.0.2.1", PROMPT, "could not set an IPv4 address")
        g.run("fwtest.app serve 22 2323 -u 5300", "fwtest: serving 22 2323 udp 5300", "the test server did not start")
        g.run("socketfilterfw --setglobalstate on; socketfilterfw --setblockall on; socketfilterfw --setstealthmode on", "Firewall stealth mode is on", "could not set block all and stealth mode")
        peer.routing = True
        peer.advertise()
        g.until("ip -6 addr", "2001:db8:1:0:5054:ff:fe12:3456/64 scope global dynamic\r\n", "a router advertisement did not get through block all and stealth mode")
        ns = bytes([135, 0, 0, 0, 0, 0, 0, 0]) + GUEST6 + bytes([1, 1]) + PEER_MAC
        solicited = socket.inet_pton(socket.AF_INET6, "ff02::1:ff12:3456")
        if not peer.ask(frame6(b"\x33\x33\xff\x12\x34\x56", PEER6, solicited, 58, ns, 255), lambda s: s[1] == 58 and s[4][0] == 136, 3):
            g.fail("a neighbour solicitation was not answered in block all and stealth mode")
        check("block all and stealth", {"tcp6 22": "nothing", "tcp6 2323": "nothing", "tcp4 2424": "nothing", "ping6": False, "ping4": False, "udp6 5300": "nothing", "udp4 5300": "nothing"})
        g.run("socketfilterfw --setblockall off", "Firewall has block all state set to disabled.", "could not turn block all off")
        check("stealth", {"tcp6 22": "syn-ack", "tcp6 2323": "nothing", "tcp4 2424": "nothing", "ping6": False, "ping4": False, "udp6 5300": "nothing", "udp4 5300": "nothing"})
        g.run("socketfilterfw --setstealthmode off", "Firewall stealth mode is off", "could not turn stealth mode off")
        check("firewall on", {"tcp6 22": "syn-ack", "tcp6 2323": "rst", "tcp4 2424": "rst", "ping6": True, "ping4": True, "udp6 5300": "icmp 1/4", "udp4 5300": "icmp 3/3"})
        g.run("pfctl -si", "Status: Enabled", "pfctl -si failed")
        g.run("socketfilterfw --setglobalstate off", "Firewall is disabled. (State = 0)", "could not turn the firewall off")
        check("firewall off", {"tcp6 22": "syn-ack", "tcp6 2323": "syn-ack", "tcp4 2424": "rst", "ping6": True, "ping4": True, "udp6 5300": "reply", "udp4 5300": "reply"})
        g.finish()
    finally:
        g.close()
        peer.sock.close()


def card(tmp):
    part = os.path.join(tmp, "part.img")
    with open(part, "wb") as f:
        f.truncate(SECTORS * 512)
    subprocess.run(["newfs_msdos", "-F", "32", "-v", "BRAMBLE", "-S", "512", "-s", str(SECTORS), part], check=True, capture_output=True)
    path = os.path.join(tmp, "sd.img")
    mbr = bytearray(512)
    mbr[446:462] = bytes([0, 0, 0, 0, 0x0C, 0, 0, 0]) + struct.pack("<II", START, SECTORS)
    mbr[510:512] = b"\x55\xaa"
    with open(path, "wb") as f:
        f.write(mbr)
        f.write(bytes((START - 1) * 512))
        f.write(open(part, "rb").read())
        f.truncate(128 << 20)
    os.remove(part)
    return path


def card_files(tmp, path):
    part = os.path.join(tmp, "check.img")
    with open(path, "rb") as f:
        f.seek(START * 512)
        open(part, "wb").write(f.read(SECTORS * 512))
    mnt = os.path.join(tmp, "mnt")
    os.makedirs(mnt, exist_ok=True)
    subprocess.run(["hdiutil", "attach", "-readonly", "-nobrowse", "-mountpoint", mnt, part], check=True, capture_output=True)
    try:
        read = lambda n: open(os.path.join(mnt, "bramble", n)).read() if os.path.exists(os.path.join(mnt, "bramble", n)) else ""
        found = read("pf.conf"), read("firewall.conf")
    finally:
        subprocess.run(["hdiutil", "detach", mnt], capture_output=True)
        os.remove(part)
    return found


def settings_window(g):
    dock = [int(v) for v in g.last(r"desktop: dock at ([\d ]+)").split()]
    g.click(dock[5], dock[-1])
    g.expect("desktop: System Settings opened", "System Settings did not open")
    g.expect("settings: panes at ", "System Settings did not draw its panes")
    g.pump(None, 0.8)
    fx, fy, fw, fh = [int(v) for v in re.findall(rb"desktop: System Settings opened window \d+ at (-?\d+) (-?\d+) (\d+)x(\d+)", g.out)[-1]]
    content = int(g.last(r"settings: content \d+x(\d+)"))
    top = fy + fh - content
    panes = [int(v) for v in g.last(r"settings: panes at ([\d ]+)").split()]
    g.click(fx + panes[0], top + panes[1 + 1])
    g.expect("settings: pane Network", "the Network pane did not open")
    return fx, top, content


def toggle(g, where, name, done, why):
    fx, top, content = where
    for _ in range(20):
        spots = re.findall(rf"settings: firewall {re.escape(name)} at (\d+) (-?\d+)".encode(), g.out)
        if not spots:
            g.pump(None, 0.5)
            continue
        x, y = int(spots[-1][0]), int(spots[-1][1])
        if 70 < y < content - 20:
            start = len(g.out)
            g.click(fx + x, top + y)
            if not g.pump(done, 10, start):
                g.fail(why)
            g.mark = g.out.index(done.encode(), start) + len(done)
            return
        g.monitor(f"mouse_move {fx + 400 - g.pos[0]} {top + content // 2 - g.pos[1]}", 0.2)
        g.pos = (fx + 400, top + content // 2)
        for _ in range(min(10, (abs(y - content // 2) + 35) // 36)):
            g.monitor(f"mouse_move 0 0 {-1 if y >= content - 20 else 1}", 0.1)
        g.pump(None, 0.8)
    g.fail(f"{why}: the {name} switch was not shown")


def serial_shell(g):
    g.write("root\n")
    g.pump(None, 0.5)
    g.write("root\n")
    if not g.pump(PROMPT, 10, len(g.out) - 200):
        g.fail("no shell on the serial line")
    g.mark = len(g.out)


def card_session(pi3, tmp):
    sd = card(tmp)
    fwd = {22: free_port(), 2323: free_port(), 2424: free_port()}
    net = ",".join(f"hostfwd=tcp:127.0.0.1:{h}-:{p}" for p, h in fwd.items())
    qemu = pi3 + ["-drive", f"if=sd,format=raw,file={sd}", "-global", f"bcm2835-fb.xres={WIDTH}", "-global", f"bcm2835-fb.yres={HEIGHT}", "-device", "usb-net,netdev=n0", "-netdev", f"user,id=n0,{net}"]
    g = Guest(qemu, 240)
    try:
        g.expect("keeps every folder on the card", "the card was not used")
        g.expect("desktop: ", "the desktop did not start", 120)
        g.pump(None, 1.5)
        g.type("root\n")
        g.expect("desktop: root logged in", "the desktop login failed")
        g.pump(None, 1.0)
        serial_shell(g)
        g.until("ip addr", "inet 10.0.2.15/24", "no DHCP address on the USB network", 40)
        g.run("fwtest.app serve 22 2323", "fwtest: serving 22 2323", "the test server did not start")
        expect_ports(g, fwd, {2424: "refused"}, "first start, firewall off")
        where = settings_window(g)
        toggle(g, where, "enabled", "firewall: on (block all 0, stealth 0)", "the Firewall switch in System Settings did not turn the firewall on")
        g.expect("settings: firewall 1 block all 0 stealth 0", "System Settings did not show the firewall on")
        toggle(g, where, "stealth", "firewall: on (block all 0, stealth 1)", "the stealth mode switch did not work")
        expect_ports(g, fwd, {22: "open: fwtest 22", 2323: "silent", 2424: "silent"}, "firewall on in System Settings, stealth mode")
        g.run(f"printf '%s\\n' {shlex.quote(EXTRA)} >> /etc/pf.conf && pfctl -f /etc/pf.conf; echo loaded=$?", "loaded=0", "pfctl -f /etc/pf.conf failed")
        g.run("socketfilterfw --add 8080/tcp", "8080/tcp added to the firewall", "--add failed")
        expect_ports(g, fwd, {2323: "open: fwtest 2323", 2424: "silent"}, "a rule added to /etc/pf.conf")
        g.write("poweroff\r")
        g.expect("Shutting down", "poweroff did not start")
        g.pump(None, 2.0)
    finally:
        g.close()
    rules, fw = card_files(tmp, sd)
    if EXTRA not in rules or 'anchor "com.bramble.firewall"' not in rules:
        print(f"\nFAIL: pf.conf on the card does not hold the edited rules:\n{rules}")
        raise SystemExit(1)
    for want in ["enabled=yes", "stealth=yes", "blockall=no", "allow=sshd", "allow=8080/tcp"]:
        if want not in fw.splitlines():
            print(f"\nFAIL: firewall.conf on the card does not say {want}:\n{fw}")
            raise SystemExit(1)
    print("\n[fw-test] the card holds pf.conf and firewall.conf")
    g = Guest(qemu, 240)
    try:
        g.expect("pf: enabled with 3 rules from /etc/pf.conf, stealth mode", "the firewall was not on at the second start")
        at = g.mark
        g.expect("desktop: ", "the desktop did not start", 120)
        if not g.pump("net: eth0 leased", secs(60), at):
            g.fail("DHCP did not get through the firewall at the start")
        g.pump(None, 1.5)
        g.type("root\n")
        g.expect("desktop: root logged in", "the desktop login failed")
        g.pump(None, 1.0)
        serial_shell(g)
        g.run("pfctl -sr", f"pass in proto tcp from any to any port = 2323 flags S/SA keep state label \"custom\"", "the edited rules were not loaded after the restart")
        g.run("socketfilterfw --getstealthmode", "Firewall stealth mode is on", "stealth mode was not kept")
        g.run("socketfilterfw --listapps", "(8080/tcp, TCP 8080)", "the added service was not kept")
        g.run("fwtest.app serve 22 2323", "fwtest: serving 22 2323", "the test server did not start")
        expect_ports(g, fwd, {22: "open: fwtest 22", 2323: "open: fwtest 2323", 2424: "silent"}, "after the restart")
        where = settings_window(g)
        toggle(g, where, "enabled", "firewall: off (block all 0, stealth 1)", "the Firewall switch did not turn the firewall off")
        expect_ports(g, fwd, {22: "open: fwtest 22", 2323: "open: fwtest 2323", 2424: "refused"}, "firewall off in System Settings")
        g.run("pfctl -si", "Status: Disabled", "pfctl -si did not show the filter off")
        g.write("poweroff\r")
        g.expect("Shutting down", "poweroff did not start")
        g.pump(None, 2.0)
    finally:
        g.close()
    fw = card_files(tmp, sd)[1]
    if "enabled=no" not in fw.splitlines():
        print(f"\nFAIL: firewall.conf on the card still has the firewall on:\n{fw}")
        raise SystemExit(1)


def main():
    args = sys.argv[1:]
    split = args.index("--")
    pi3, qemu = shlex.split(" ".join(args[:split])), args[split + 1:]
    only = os.environ.get("FW_SESSIONS", "settings,pfctl,raw,card").split(",")
    made, ports = services()
    tmp = tempfile.mkdtemp(prefix="bramble-fw-card-")
    try:
        if "settings" in only:
            settings_session(qemu, ports)
        if "pfctl" in only:
            pfctl_session(qemu, ports)
        if "raw" in only:
            raw_session(qemu)
        if "card" in only:
            card_session(pi3, tmp)
    finally:
        for s in made:
            s.shutdown()
        shutil.rmtree(tmp, ignore_errors=True)
    card = ("; pf.conf and firewall.conf kept on a card image across a restart, then turned off"
            if "card" in only else
            "; System Settings switches (card session left out: it drives the Pi's SD card and its card reader)")
    print("\nPASS: firewall off by default; socketfilterfw on, stealth, block all and off over IPv4 host forwards; allowed and blocked ports;"
          " state for outgoing TCP, UDP and ping over IPv4 and IPv6; DHCP, router advertisements and neighbour discovery through block-all stealth mode;"
          " pfctl -e, -d, -f, -nf, -f -, -sr, -vsr, -ss, -si, -F, -z, root only; port ranges, quick, return and drop, keep and no state, max-src-conn-rate, log;"
          " IPv4 and IPv6 packets from a raw peer: RST, ICMP and ICMPv6 port unreachable, stealth silence, echo"
          + card)
    return 0


if __name__ == "__main__":
    sys.exit(main())
