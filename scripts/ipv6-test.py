#!/usr/bin/env python3
import http.server
import os
import select
import socket
import socketserver
import struct
import subprocess
import sys
import tempfile
import threading
import time

# One factor for every budget (scripts/wyse-run.py passes it on the emulated
# x86; the Pi leaves it at 1).
SLOW = int(os.environ.get("BRAMBLE_SLOW", "1"))
ISA_EXIT = int(os.environ.get("BRAMBLE_ISA_EXIT", "0"))
TIMEOUT = 150
PROMPT = "root@bramble:~# "
HELLO = b"hello over IPv6\n"
GUEST_MAC = bytes.fromhex("525400123456")
GUEST_ID = bytes.fromhex("505400fffe123456")
SLAAC = "fec0::5054:ff:fe12:3456/64"
LINK = "fe80::5054:ff:fe12:3456/64"
ROUTER_MAC = bytes.fromhex("020000000001")
OTHER_MAC = bytes.fromhex("020000000099")
ROUTER = socket.inet_pton(socket.AF_INET6, "fe80::1")
PREFIX = socket.inet_pton(socket.AF_INET6, "2001:db8:1::")
TAKEN_PREFIX = socket.inet_pton(socket.AF_INET6, "2001:db8:2::")
DNS = socket.inet_pton(socket.AF_INET6, "2001:db8:1::53")
NAME = "bramble-v6.test"
NAME_V6 = "2001:db8:1::99"
NAME_V4 = "192.0.2.99"
GUEST_PORT = 7000


class Guest:
    def __init__(self, qemu):
        self.mon_path = os.path.join(tempfile.mkdtemp(prefix="bramble-ipv6-"), "monitor")
        cmd = qemu + ["-monitor", f"unix:{self.mon_path},server,nowait"]
        self.proc = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        self.out = b""
        self.deadline = time.time() + TIMEOUT * SLOW
        self.mon = None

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

    def write(self, text):
        self.proc.stdin.write(text.encode())
        self.proc.stdin.flush()

    def run(self, command, expect, why, seconds=20):
        start = len(self.out)
        self.write(command + "\r")
        if not self.pump(expect, seconds, start):
            self.fail(why)
        found = self.out.index(expect.encode(), start) + len(expect)
        if expect != PROMPT and not self.pump(PROMPT, seconds, found):
            self.fail(f"no prompt after: {why}")
        return self.out[start:].decode(errors="replace")

    def until(self, command, expect, why, seconds=15):
        end = time.time() + seconds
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
        if not self.pump(PROMPT, 10):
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
        if not self.pump("input test: done", 20, start):
            self.fail("poweroff did not end the test")
        self.proc.wait(timeout=20)
        self.pump(None, 1)
        if self.proc.returncode != ISA_EXIT:
            self.fail(f"kernel exited with {self.proc.returncode}, expected {ISA_EXIT}")

    def close(self):
        if self.mon:
            self.mon.close()
        if self.proc.poll() is None:
            self.proc.kill()


class Lines(socketserver.StreamRequestHandler):
    def handle(self):
        line = self.rfile.readline().decode(errors="replace").rstrip("\n")
        if line.startswith("echo "):
            self.wfile.write(line[5:].upper().encode() + b"\n")


class Pong(socketserver.BaseRequestHandler):
    def handle(self):
        data, sock = self.request
        if data == b"ping":
            sock.sendto(b"pong", self.client_address)


class Www(http.server.SimpleHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *args):
        pass

    def do_GET(self):
        self.send_response(200)
        self.send_header("Content-Length", str(len(HELLO)))
        self.end_headers()
        self.wfile.write(HELLO)


def servers():
    def six(base):
        return type("Six", (base,), {"address_family": socket.AF_INET6, "daemon_threads": True})

    made = [
        six(socketserver.ThreadingTCPServer)(("::1", 0), Lines),
        six(socketserver.ThreadingUDPServer)(("::1", 0), Pong),
        socketserver.ThreadingTCPServer(("127.0.0.1", 0), Lines),
        socketserver.ThreadingUDPServer(("127.0.0.1", 0), Pong),
        six(http.server.ThreadingHTTPServer)(("::1", 0), Www),
    ]
    for s in made:
        threading.Thread(target=s.serve_forever, daemon=True).start()
    return made, [s.server_address[1] for s in made]


def free_port(kind=socket.SOCK_STREAM):
    with socket.socket(socket.AF_INET, kind) as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def call_guest(g, port, result):
    deadline = time.time() + 60
    while b"cnet6: listening on" not in g.out and time.time() < deadline:
        time.sleep(0.1)
    while time.time() < deadline:
        try:
            with socket.create_connection(("127.0.0.1", port), timeout=10) as c:
                c.sendall(b"hello server\n")
                reply = c.recv(256)
                if reply:
                    result.append(reply)
                    return
        except OSError:
            pass
        time.sleep(0.3)


def checksum(data):
    if len(data) % 2:
        data += b"\0"
    acc = sum(struct.unpack(f">{len(data) // 2}H", data))
    while acc >> 16:
        acc = (acc & 0xFFFF) + (acc >> 16)
    return ~acc & 0xFFFF


def upper(src, dst, proto, body):
    pseudo = src + dst + struct.pack(">IxxxB", len(body), proto)
    c = checksum(pseudo + body[:2] + b"\0\0" + body[4:]) if proto == 58 else checksum(pseudo + body[:6] + b"\0\0" + body[8:])
    if proto == 58:
        return body[:2] + struct.pack(">H", c) + body[4:]
    return body[:6] + struct.pack(">H", c or 0xFFFF) + body[8:]


def frame(dst_mac, src, dst, proto, body, hops=255):
    body = upper(src, dst, proto, body)
    return dst_mac + ROUTER_MAC + b"\x86\xdd" + struct.pack(">IHBB", 0x60000000, len(body), proto, hops) + src + dst + body


def multicast_mac(ip):
    return b"\x33\x33" + ip[12:]


class Router(threading.Thread):
    def __init__(self):
        super().__init__(daemon=True)
        self.sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        self.sock.bind(("127.0.0.1", 0))
        self.port = self.sock.getsockname()[1]
        self.qemu_port = free_port(socket.SOCK_DGRAM)
        self.reports = set()
        self.queries = []
        self.defended = 0

    def send(self, f):
        self.sock.sendto(f, ("127.0.0.1", self.qemu_port))

    def run(self):
        while True:
            try:
                f, _ = self.sock.recvfrom(2048)
                self.handle(f)
            except OSError:
                return

    def ours(self, a):
        return a == ROUTER or (a[:8] == PREFIX[:8] and a[8:] != GUEST_ID)

    def handle(self, f):
        if len(f) < 54 or f[12:14] != b"\x86\xdd":
            return
        smac, p = f[6:12], f[14:]
        length, proto = struct.unpack(">HB", p[4:7])
        src, dst, body = p[8:24], p[24:40], p[40 : 40 + length]
        if proto == 0 and body[0] == 58:
            m = body[(body[1] + 1) * 8 :]
            if m[0] == 143:
                for k in range(struct.unpack(">H", m[6:8])[0]):
                    self.reports.add(socket.inet_ntop(socket.AF_INET6, m[8 + 20 * k + 4 : 8 + 20 * k + 20]))
            return
        if proto == 58 and body[0] == 133:
            self.advertise()
        elif proto == 58 and body[0] == 135:
            target = body[8:24]
            if src == bytes(16) and target == TAKEN_PREFIX[:8] + GUEST_ID:
                self.defended += 1
                na = bytes([136, 0, 0, 0, 0x20, 0, 0, 0]) + target + bytes([2, 1]) + OTHER_MAC
                self.send(frame(multicast_mac(bytes(15) + b"\x01"), target, socket.inet_pton(socket.AF_INET6, "ff02::1"), 58, na))
            elif src != bytes(16) and self.ours(target):
                na = bytes([136, 0, 0, 0, 0x60, 0, 0, 0]) + target + bytes([2, 1]) + ROUTER_MAC
                self.send(frame(smac, target, src, 58, na))
        elif proto == 58 and body[0] == 128 and self.ours(dst):
            self.send(frame(smac, dst, src, 58, bytes([129]) + body[1:], 64))
        elif proto == 17 and dst == DNS and struct.unpack(">H", body[2:4])[0] == 53:
            sport = struct.unpack(">H", body[0:2])[0]
            reply = self.answer(body[8:])
            if reply:
                self.send(frame(smac, DNS, src, 17, struct.pack(">HHHH", 53, sport, 8 + len(reply), 0) + reply, 64))

    def advertise(self):
        ra = bytes([134, 0, 0, 0, 64, 0]) + struct.pack(">HII", 1800, 0, 0)
        ra += bytes([1, 1]) + ROUTER_MAC
        ra += bytes([5, 1, 0, 0]) + struct.pack(">I", 1500)
        ra += bytes([3, 4, 64, 0xC0]) + struct.pack(">III", 3600, 1800, 0) + PREFIX
        ra += bytes([3, 4, 64, 0x40]) + struct.pack(">III", 3600, 1800, 0) + TAKEN_PREFIX
        ra += bytes([25, 3, 0, 0]) + struct.pack(">I", 600) + DNS
        all_nodes = socket.inet_pton(socket.AF_INET6, "ff02::1")
        self.send(frame(multicast_mac(all_nodes), ROUTER, all_nodes, 58, ra))

    def answer(self, q):
        if len(q) < 17:
            return None
        ident, qd = struct.unpack(">H", q[:2])[0], struct.unpack(">H", q[4:6])[0]
        at, labels = 12, []
        while at < len(q) and q[at]:
            labels.append(q[at + 1 : at + 1 + q[at]].decode(errors="replace"))
            at += 1 + q[at]
        at += 1
        if qd != 1 or at + 4 > len(q):
            return None
        kind = struct.unpack(">H", q[at : at + 2])[0]
        question = q[12 : at + 4]
        name = ".".join(labels).lower()
        self.queries.append((name, kind))
        data = {28: socket.inet_pton(socket.AF_INET6, NAME_V6), 1: socket.inet_aton(NAME_V4)}.get(kind) if name == NAME else None
        if name != NAME:
            return struct.pack(">HHHHHH", ident, 0x8183, 1, 0, 0, 0) + question
        if data is None:
            return struct.pack(">HHHHHH", ident, 0x8180, 1, 0, 0, 0) + question
        return struct.pack(">HHHHHH", ident, 0x8180, 1, 1, 0, 0) + question + struct.pack(">HHHIH", 0xC00C, kind, 1, 60, len(data)) + data


def slirp(qemu, ports):
    tcp6, udp6, tcp4, udp4, www = ports
    host_port = free_port()
    qemu = [a + f",ipv4=on,ipv6=on,hostfwd=tcp:127.0.0.1:{host_port}-:{GUEST_PORT}" if a.startswith("user,id=n0") else a for a in qemu]
    g = Guest(qemu)
    try:
        g.login()
        g.until("ip -6 addr", f"{SLAAC} scope site dynamic\r\n", "no SLAAC address from the router advertisement")
        text = g.run("ip -6 addr", PROMPT, "ip -6 addr failed")
        for want in (f"inet6 {SLAAC} scope site dynamic", f"inet6 {LINK} scope link", "valid_lft forever preferred_lft forever"):
            if want not in text:
                g.fail(f"ip -6 addr did not show {want!r}")
        if "inet 10.0.2.15" in text:
            g.fail("ip -6 addr showed an IPv4 address")
        g.run("ip -6 route", "default via fe80::2 dev eth0 proto ra", "ip -6 route did not show the router")
        g.run("ip addr", "inet 10.0.2.15/24 brd 10.0.2.255 scope global dynamic eth0", "ip addr lost the IPv4 address")
        g.run("ifconfig eth0", "inet6 fec0::5054:ff:fe12:3456  prefixlen 64  scopeid 0x40<site>", "ifconfig did not show the IPv6 address")
        g.run("ping6 -c 3 fe80::2", "3 packets transmitted, 3 received, 0% packet loss", "ping6 to the router failed")
        g.run("ping -6 -c 2 fec0::2%eth0", "2 packets transmitted, 2 received, 0% packet loss", "ping -6 with a scope failed")
        g.run("ping -c 2 10.0.2.2", "2 packets transmitted, 2 received, 0% packet loss", "IPv4 ping stopped working")
        g.run(f"wget -q -O - http://[fec0::2]:{www}/hello.txt", "\r\nhello over IPv6\r\n", "wget over IPv6 failed")
        g.run(f"cnet6.app tcp fec0::2 {tcp6}; echo status=$?", "status=0", "TCP over IPv6 failed")
        g.run(f"cnet6.app udp fec0::2 {udp6}; echo status=$?", "status=0", "UDP over IPv6 failed")
        g.run(f"cnet6.app mapped 10.0.2.2 {tcp4} {udp4}; echo status=$?", "status=0", "v4-mapped addresses or IPV6_V6ONLY failed")
        served = []
        caller = threading.Thread(target=call_guest, args=(g, host_port, served), daemon=True)
        caller.start()
        g.run(f"cnet6.app serve {GUEST_PORT}; echo status=$?", "status=0", "a dual-stack listener did not take an IPv4 client")
        caller.join(5)
        if served != [b"HELLO SERVER\n"]:
            g.fail(f"the Mac got {served!r} from the guest's IPv6 listener")
        g.run("cnet6.app ping -r -c 2 fec0::2; echo status=$?", "status=0", "a raw ICMPv6 socket failed for root")
        g.run("cnet6.app ping -r -c 2 10.0.2.2; echo status=$?", "status=0", "a raw ICMP socket failed for root")
        g.run("printf 'alicepass1\\nalicepass1\\n' | adduser alice", "uid 1000", "adduser failed")
        text = g.run("sudo -u alice cnet6.app ping -c 2 fec0::2; echo status=$?", "status=", "the ping socket run did not finish")
        if "with a ping socket" not in text or "2 packets transmitted, 2 received" not in text or "status=0" not in text:
            g.fail("an ICMPv6 ping socket did not work for a normal user")
        g.run("sudo -u alice cnet6.app ping -c 2 10.0.2.2; echo status=$?", "2 packets transmitted, 2 received", "an ICMP ping socket did not work for a normal user")
        g.run("sudo -u alice cnet6.app ping -r -c 1 10.0.2.2; echo status=$?", "socket: Operation not permitted", "a normal user got a raw socket")
        g.monitor("set_link n0 off")
        g.until("ip link", "state DOWN", "the link going down was not noticed")
        if SLAAC in g.run("ip -6 addr", PROMPT, "ip -6 addr failed"):
            g.fail("the IPv6 address stayed after the link went down")
        g.monitor("set_link n0 on")
        g.until("ip -6 addr", f"{SLAAC} scope site dynamic\r\n", "SLAAC did not come back with the link")
        g.run("ping6 -c 1 fec0::2", "1 packets transmitted, 1 received", "ping6 failed after the link came back")
        g.finish()
    finally:
        g.close()


def routed(qemu):
    router = Router()
    router.start()
    net = f"dgram,id=n0,local.type=inet,local.host=127.0.0.1,local.port={router.qemu_port},remote.type=inet,remote.host=127.0.0.1,remote.port={router.port}"
    g = Guest([net if a.startswith("user,id=n0") else a for a in qemu])
    try:
        g.login()
        g.until("ip -6 addr", "2001:db8:1:0:5054:ff:fe12:3456/64 scope global dynamic\r\n", "no global SLAAC address on a routed network")
        g.until("ip -6 addr", "2001:db8:2:0:5054:ff:fe12:3456/64 scope global dynamic dadfailed", "duplicate address detection missed an address in use")
        if not router.defended:
            g.fail("the guest never probed the address the router defends")
        g.run("ip -6 route", "2001:db8:1::/64 dev eth0 proto ra", "the on-link prefix route is missing")
        if "2001:db8:2::/64" in g.run("ip -6 route", PROMPT, "ip -6 route failed"):
            g.fail("a prefix without the on-link flag became a route")
        g.run("cat /etc/resolv.conf", "nameserver 2001:db8:1::53", "the RDNSS server did not reach resolv.conf")
        g.run(f"host {NAME}", f"{NAME} has IPv6 address {NAME_V6}", "host did not find the AAAA record")
        g.run(f"host -t A {NAME}", f"{NAME} has address {NAME_V4}", "host -t A failed over an IPv6 name server")
        text = g.run(f"cnet6.app resolve {NAME}; echo status=$?", "status=", "the musl lookup did not finish")
        if f"AAAA {NAME_V6}" not in text or "status=0" not in text:
            g.fail("musl's getaddrinfo did not return the AAAA record")
        if (NAME, 28) not in router.queries:
            g.fail("no AAAA query reached the name server")
        g.run("ping6 -c 2 2001:db8:1::1", "2 packets transmitted, 2 received", "ping6 to an on-link host failed")
        g.run(f"ping -6 -c 1 {NAME}", f"PING {NAME} ({NAME_V6})", "ping -6 did not use the AAAA record")
        if "ff02::1:ff12:3456" not in router.reports:
            g.fail(f"no MLD report for the solicited-node group (saw {sorted(router.reports)})")
        g.finish()
    finally:
        g.close()


def main():
    qemu = sys.argv[1:]
    made, ports = servers()
    try:
        slirp(qemu, ports)
        routed(qemu)
    finally:
        for s in made:
            s.shutdown()
    print("\nPASS: SLAAC, link-local, ip -6 and ifconfig, ping6 to the router, wget, TCP and UDP over IPv6, v4-mapped and IPV6_V6ONLY, a dual-stack listener, raw ICMP and ICMPv6 for root, ping sockets for a normal user, link down/up, RDNSS, AAAA lookups (host and musl), DAD conflict, MLD reports")
    return 0


if __name__ == "__main__":
    sys.exit(main())
