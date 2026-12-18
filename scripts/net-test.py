#!/usr/bin/env python3
import hashlib
import http.server
import os
import select
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import time

# One factor for every budget: scripts/wyse-run.py passes it for the emulated
# x86, which boots and runs several times slower than the Pi's emulator; on the
# Pi the budgets keep their values. `pump` is the single place a wait is given.
SLOW = int(os.environ.get("BRAMBLE_SLOW", "1"))
ISA_EXIT = int(os.environ.get("BRAMBLE_ISA_EXIT", "0"))
TIMEOUT = 110 * SLOW
HELLO = b"hello from the host\n"
MOVED = b"moved to /hello.txt\n"
BOOT_LINE = "net: eth0 52:54:00:12:34:56 10.0.2.15/24 via 10.0.2.2"


def serve(root):
    class Handler(http.server.SimpleHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def __init__(self, *args, **kwargs):
            super().__init__(*args, directory=root, **kwargs)

        def log_message(self, *args):
            pass

        def do_GET(self):
            if self.path == "/redirect":
                self.send_response(302)
                self.send_header("Location", "/hello.txt")
                self.send_header("Content-Length", str(len(MOVED)))
                self.end_headers()
                self.wfile.write(MOVED)
            elif self.path == "/chunked":
                self.send_response(200)
                self.send_header("Transfer-Encoding", "chunked")
                self.end_headers()
                for part in (b"chunked ", b"reply", b"\n"):
                    self.wfile.write(b"%x\r\n%s\r\n" % (len(part), part))
                self.wfile.write(b"0\r\n\r\n")
                self.close_connection = True
            else:
                super().do_GET()

    httpd = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    threading.Thread(target=httpd.serve_forever, daemon=True).start()
    return httpd


NTP_TIME = 1803902400


def time_server(honest):
    sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    sock.bind(("127.0.0.1", 0))

    def run():
        while True:
            data, addr = sock.recvfrom(512)
            if len(data) < 48:
                continue
            origin = data[40:48] if honest else bytes(8)
            secs = NTP_TIME + 2208988800
            reply = bytes([0x24, 2, 6, 0xEC]) + bytes(20) + origin + struct.pack(">II", secs, 0) + struct.pack(">II", secs, 0)
            sock.sendto(reply, addr)

    threading.Thread(target=run, daemon=True).start()
    return sock.getsockname()[1]


class Guest:
    def __init__(self, qemu):
        self.mon_path = os.path.join(tempfile.mkdtemp(prefix="bramble-net-"), "monitor")
        cmd = qemu + ["-monitor", f"unix:{self.mon_path},server,nowait"]
        self.proc = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        self.out = b""
        self.deadline = time.time() + TIMEOUT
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
        if not self.pump("# ", seconds, found):
            self.fail(f"no prompt after: {why}")
        return self.out[start:].decode(errors="replace")

    def login(self):
        if not self.pump(BOOT_LINE, 30):
            self.fail("no DHCP lease at boot")
        if not self.pump("bramble login: ", 30):
            self.fail("kernel did not reach the login prompt")
        time.sleep(0.3)
        self.write("root\r")
        if not self.pump("Password: ", 10):
            self.fail("no password prompt")
        self.write("root\r")
        if not self.pump("root@bramble:~# ", 10):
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


def full(qemu, url, digest):
    g = Guest(qemu)
    try:
        g.login()
        g.run("ip addr", "inet 10.0.2.15/24 brd 10.0.2.255 scope global dynamic eth0", "ip addr did not show the lease")
        g.run("ip route", "default via 10.0.2.2 dev eth0", "ip route did not show the gateway")
        g.run("ping -c 3 10.0.2.2", "3 packets transmitted, 3 received, 0% packet loss", "ping 10.0.2.2 failed")
        g.run(f"cd /tmp && wget -q {url}/hello.txt && cat hello.txt", "\r\nhello from the host\r\n", "wget of a small file failed")
        g.run(f"wget {url}/big.bin && sha512sum big.bin | cut -c1-32", "\r\n" + digest[:32] + "\r\n", "wget of a 1 MiB file failed", 40)
        g.run(f"curl -sL {url}/redirect", "\r\nhello from the host\r\n", "curl -L did not follow a redirect")
        g.run(f"curl {url}/redirect; echo status=$?", "\r\nmoved to /hello.txt\r\nstatus=0\r\n", "curl without -L did not print the redirect")
        g.run(f"curl {url}/chunked | wc -c", "\r\n14\r\n", "curl did not decode a chunked reply")
        g.run("curl https://example.com; echo $?", "HTTPS is not supported yet\r\n1\r\n", "https was not refused clearly")
        g.run("curl http://10.0.2.2:1/; echo $?", "Connection refused\r\n7\r\n", "a closed port was not refused")
        text = g.run("curl -s http://10.0.2.2:1/; echo status=$?", "\r\nstatus=7\r\n", "curl -s did not end with status 7")
        if "Connection refused" in text:
            g.fail("curl -s printed its error")
        g.run("curl -sS http://10.0.2.2:1/; echo status=$?", "Connection refused\r\nstatus=7\r\n", "curl -sS did not print its error")
        good = time_server(True)
        bad = time_server(False)
        g.run(f"timesync 10.0.2.2:{bad}; echo status=$?", "status=1", "a time reply with the wrong cookie was accepted", 20)
        g.run(f"timesync 10.0.2.2:{good}", "2027-03-01 12:00:00 UTC", "timesync did not set the clock")
        g.run("date -u +%Y-%m-%d", "\r\n2027-03-01\r\n", "the clock did not keep the time from the server")
        text = g.run("host bramble-test.invalid; echo status=$?", "status=1", "host did not finish", 20)
        if not any(s in text for s in ("NXDOMAIN", "timed out", "Temporary failure")):
            g.fail("host gave no recognisable answer")
        g.monitor("set_link n0 off")
        g.run("ip link", "state DOWN", "the link going down was not noticed")
        g.monitor("set_link n0 on")
        for _ in range(20):
            if "inet 10.0.2.15/24" in g.run("ip addr", "link/ether", "ip addr failed"):
                break
            time.sleep(0.25)
        else:
            g.fail("DHCP did not restart after the link came back")
        g.run("ping -c 1 10.0.2.2", "1 packets transmitted, 1 received", "ping failed after the link came back")
        g.run("ifconfig eth0 10.0.2.20/24 gateway 10.0.2.2 dns 10.0.2.3", "eth0: fixed address 10.0.2.20/24 via 10.0.2.2, DNS 10.0.2.3", "ifconfig did not set a fixed address")
        g.run("ip addr", "inet 10.0.2.20/24 brd 10.0.2.255 scope global eth0", "ip addr did not show the fixed address")
        g.run("ip route", "default via 10.0.2.2 dev eth0 proto static", "ip route did not show the fixed router")
        g.run("ping -c 2 10.0.2.2", "2 packets transmitted, 2 received", "ping failed from the fixed address")
        g.run(f"wget -q -O - {url}/hello.txt", "\r\nhello from the host\r\n", "wget failed from the fixed address")
        g.monitor("set_link n0 off")
        g.run("ip link", "state DOWN", "the link going down was not noticed")
        g.monitor("set_link n0 on")
        for _ in range(20):
            if "inet 10.0.2.20/24" in g.run("ip addr", "link/ether", "ip addr failed"):
                break
            time.sleep(0.25)
        else:
            g.fail("the fixed address did not come back with the link")
        g.run("ifconfig eth0 10.0.2.255/24; echo status=$?", "status=1", "a broadcast address was accepted")
        g.run("ifconfig eth0 dhcp", "eth0: using DHCP", "ifconfig could not go back to DHCP")
        for _ in range(20):
            if "inet 10.0.2.15/24" in g.run("ip addr", "link/ether", "ip addr failed"):
                break
            time.sleep(0.25)
        else:
            g.fail("DHCP did not come back after ifconfig eth0 dhcp")
        g.run("ping -c 1 10.0.2.2", "1 packets transmitted, 1 received", "ping failed after going back to DHCP")
        g.finish()
    finally:
        g.close()


def modern(qemu, url):
    g = Guest(qemu + ["-global", "virtio-mmio.force-legacy=false"])
    try:
        g.login()
        g.run("ping -c 2 10.0.2.2", "2 packets transmitted, 2 received", "ping failed on modern virtio")
        g.run(f"wget -q -O - {url}/hello.txt", "\r\nhello from the host\r\n", "wget failed on modern virtio")
        g.finish()
    finally:
        g.close()


def main():
    qemu = sys.argv[1:]
    root = tempfile.mkdtemp(prefix="bramble-www-")
    big = bytes((i * 7 + i // 251) & 0xFF for i in range(1 << 20))
    with open(os.path.join(root, "hello.txt"), "wb") as f:
        f.write(HELLO)
    with open(os.path.join(root, "big.bin"), "wb") as f:
        f.write(big)
    httpd = serve(root)
    url = f"http://10.0.2.2:{httpd.server_address[1]}"
    try:
        full(qemu, url, hashlib.sha512(big).hexdigest())
        modern(qemu, url)
    finally:
        httpd.shutdown()
    print("\nPASS: DHCP, ip, ping, wget, curl (-L, a redirect printed without -L, chunked, refused, -s, -sS, https), timesync (cookie check), host, link down/up, a fixed address kept across link down/up and back to DHCP, legacy and modern virtio")
    return 0


if __name__ == "__main__":
    sys.exit(main())
