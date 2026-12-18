#!/usr/bin/env python3
"""Multicast on the wire: what the frames actually are, read from the link.

Usage: python3 -I scripts/wyse-multicast-test.py --stick STICK.img [--smp 4] [--keep-log FILE]

The machine is the stage 3 stick, which carries `cmulticast.app`, and the network is a Python
program on the other end of `-netdev socket`: every Ethernet frame the guest sends arrives here as
one datagram, and a frame written back arrives in the guest as though another host had put it on
the wire. Nothing is read through user-mode networking, because user-mode networking answers for
the machine instead of showing what it sent, and it lets no IGMP in.

The questions, in the order the frames are asked of them:

  where a group frame goes    the Ethernet address of a datagram for 224.0.0.251 is
                              01:00:5e:00:00:fb (RFC 1112 §6.4, RFC 4291 §5.3 for 33:33:...:fb)
                              and not the address of the router. `send4_mc` once asked the routing
                              table for a next hop, which put the gateway's address on a frame
                              meant for the listeners' ports.
  the report of a join        an IGMP version 3 Membership Report (RFC 3376 §4.1.8, §5.1) to
                              224.0.0.22, TTL 1 (RFC 2236 §4), with a Router Alert option
                              (RFC 2113 §4, RFC 3376 §9.1), one record of CHANGE_TO_EXCLUDE over
                              the group and the source address of the machine, the checksum right,
                              and the message twice, once as the repeat of §5.1.
  the same in the other family  an MLD version 2 Report (RFC 3810 §5.2) to ff02::16 with a
                              Router Alert hop-by-hop option (RFC 2711, RFC 3810 §8), and its
                              repeat.
  a group every host is in    nothing is said at all for 224.0.0.1 or ff02::1 (RFC 2236 §6,
                              RFC 3810 §6.1).
  the end of a group          a v3 record of CHANGE_TO_INCLUDE over no source, or, once a version
                              2 querier has been heard of, an IGMP Leave Group (RFC 2236 §6,
                              RFC 3376 §5.1, RFC 3810 §6.1).
  the answer to a query       a general query in, and the report out: the delay drawn from the one
                              the query asked for (RFC 3376 §5.2), in the version the querier is
                              believed to speak (§7.2.1), to the group's own address when that is
                              what the older version has room for (RFC 2236 §9).
  suppression                 a version 2 query and somebody else's report for the group inside the
                              delay, and no answer from us (RFC 2236 §4, RFC 3376 §7.2); a version
                              3 report from a neighbour silences nobody (RFC 3376 §A.2).
  a query that is not believed  a v2 query with no Router Alert option, a group-specific query
                              sent to the wrong address, a message with a bad checksum: none of
                              them moves the machine (RFC 3376 §9.1, §4.1.11, RFC 1112 §4).
"""

import argparse
import os
import re
import select
import shutil
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import time

QEMU = os.environ.get("QEMU", "qemu-system-x86_64")
CODE_FD = "/opt/homebrew/share/qemu/edk2-x86_64-code.fd"
VARS_FD = os.environ.get("VARS_FD", "/opt/homebrew/share/qemu/edk2-i386-vars.fd")
GUEST_MAC = "52:54:00:12:34:56"
GUEST = "192.168.77.2"
PEER = "192.168.77.1"
PEER_MAC = bytes.fromhex("020000770001")
NET = "192.168.77."
BOOT_TIMEOUT = 240
PROMPT = "root@bramble:~# "

rows = []


def brief(f):
    """A one-line account of a frame, for a failing row."""
    m = igmp_of(f, {0x11, 0x12, 0x16, 0x17, 0x22})
    if m is not None:
        return f"igmp {m[0]:#04x} {socket.inet_ntoa(m[4:8]) if len(m) >= 8 else ''} {v3_groups(m) if m[0] == 0x22 else ''} len{len(m)}"
    m = mld_of(f, {0x82, 0x83, 0x84, 0x8f})
    if m is not None:
        return f"mld {m[0]:#04x} {mld2_groups(m) if m[0] == 0x8F else ''} len{len(m)}"
    return ""


def check(ok, what, evidence=""):
    rows.append((bool(ok), what, str(evidence)))
    if not ok:
        for f in (_lan.seen()[-14:] if _lan is not None else []):
            b = brief(f)
            if b:
                print(f"     saw {f['src']}->{f['dst']} {b}", flush=True)
    print(f"  {'ok  ' if ok else 'FAIL'} {what}" + (f"  [{evidence}]" if evidence else ""), flush=True)
    return bool(ok)


def checksum16(data):
    if len(data) % 2:
        data += b"\0"
    s = sum(struct.unpack(f"!{len(data) // 2}H", data))
    while s >> 16:
        s = (s & 0xFFFF) + (s >> 16)
    return ~s & 0xFFFF


def mc_mac(ip):
    """The Ethernet address of an IPv4 group: the low 23 bits of the address, of which the top
    one is zero, above 01-00-5E (RFC 1112 §6.4)."""
    b = socket.inet_aton(ip)
    return bytes([0x01, 0x00, 0x5E, b[1] & 0x7F, b[2], b[3]])


def mc_mac6(g):
    """The Ethernet address of an IPv6 group is its low 32 bits (RFC 2464 §7)."""
    return b"\x33\x33" + socket.inet_pton(socket.AF_INET6, g)[12:]


IGMP_QUERY, IGMP_V1_REPORT, IGMP_V2_REPORT, IGMP_V3_REPORT, IGMP_V2_LEAVE = 0x11, 0x12, 0x16, 0x22, 0x17
# The four message types the two MLD documents name: 130, 131 and 132 (RFC 2710 §3.1), and 143 for
# the version 2 Report (RFC 3810 §5.2).
MLD_QUERY, MLD_V1_REPORT, MLD_V1_DONE, MLD_V2_REPORT = 0x82, 0x83, 0x84, 0x8F
ALL_SYSTEMS, ALL_ROUTERS, ALL_MCAST_ROUTERS = "224.0.0.1", "224.0.0.2", "224.0.0.22"
ALL_NODES6, ALL_ROUTERS6, MLD_REPORT6 = "ff02::1", "ff02::2", "ff02::16"
FE80 = "fe80::1"
# The Router Alert option, both families: as an IPv4 option, type 148, length 4, value zero
# (RFC 2113 §4); as an IPv6 hop-by-hop option, next header 58, length 0 in units of 8 minus 2,
# and the option itself with an alignment of 0 and a value of 1 (RFC 2711 §3.2, RFC 2460 §4.3).
ALERT = bytes([148, 4, 0, 0])
HBH = bytes([58, 0, 5, 2, 0, 0, 1, 0])


class Lan:
    """The other end of the link: a wall that reads frames and puts some back.

    QEMU's `socket` netdev is a TCP connection with a four-byte length in front of every frame,
    which is the only way to see a guest's own multicast frames at all: `user` mode answers them
    itself, and the UDP form of `socket` delivered nothing in either direction here. QEMU connects
    to us, so we listen.
    """

    def __init__(self, rawlog=None):
        self.serv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        self.serv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        self.serv.bind(("127.0.0.1", 0))
        self.serv.listen(1)
        self.port = self.serv.getsockname()[1]
        self.sock = None
        # Every frame as it came, behind its length, so a failing run can be read back without
        # booting the machine a second time.
        self.rawlog = rawlog
        self.times = open(rawlog.name + ".times", "w") if rawlog is not None else None
        self.frames = []
        self.stop = False
        self.lock = threading.Lock()
        threading.Thread(target=self.accept, daemon=True).start()

    def accept(self):
        self.sock, _ = self.serv.accept()
        self.sock.settimeout(1.0)
        threading.Thread(target=self.run, daemon=True).start()
        # QEMU's socket netdev starts sending to a peer it has heard from. Nothing the machine
        # sends before its first frame is seen here, so a frame goes out every second until one
        # does: an unknown ethertype, which the machine logs and drops.
        nudge = bytes([0xff] * 6) + PEER_MAC + bytes([0xAA, 0xAA]) + bytes(56)
        while not self.stop and not self.frames:
            try:
                self.sock.sendall(struct.pack("!I", len(nudge)) + nudge)
            except OSError:
                return
            time.sleep(1.0)
        threading.Thread(target=self.advertise_forever, daemon=True).start()

    def advertise_forever(self):
        while not self.stop:
            try:
                self.advertise()
            except OSError:
                return
            time.sleep(6.0)

    def run(self):
        buf = b""
        while not self.stop:
            try:
                buf += self.sock.recv(65536)
            except socket.timeout:
                continue
            except OSError:
                return
            while len(buf) >= 4:
                ln = struct.unpack("!I", buf[:4])[0]
                if ln == 0 or ln > 65536:
                    buf = b""
                    break
                if len(buf) < 4 + ln:
                    break
                frame, buf = buf[4:4 + ln], buf[4 + ln:]
                if self.rawlog is not None:
                    self.rawlog.write(struct.pack("!I", len(frame)) + frame)
                    self.rawlog.flush()
                if self.times is not None:
                    # When each frame came off the wire, so a row that fails can be read against
                    # the clock: the question here is how late an answer is, not whether it is right.
                    self.times.write(f"{len(self.frames) + 1} {time.monotonic():.6f}\n")
                    self.times.flush()
                if len(frame) >= 14:
                    f = self.decode(bytes(frame))
                    if f is not None:
                        with self.lock:
                            self.frames.append(f)

    def decode(self, frame):
        eth_type = struct.unpack("!H", frame[12:14])[0]
        out = {"dst_mac": frame[0:6], "src_mac": frame[6:12], "type": eth_type}
        if eth_type == 0x0800:
            ip = frame[14:]
            if len(ip) < 20 or (ip[0] >> 4) != 4:
                return None
            ihl = (ip[0] & 15) * 4
            total = struct.unpack("!H", ip[2:4])[0]
            out.update(
                src=socket.inet_ntoa(ip[12:16]),
                dst=socket.inet_ntoa(ip[16:20]),
                ttl=ip[8],
                proto=ip[9],
                ihl=ihl,
                hsum=checksum16(ip[:ihl]) == 0,
                opts=ip[20:ihl],
                body=ip[ihl:total],
                tail=ip[total:],
            )
            return out
        if eth_type == 0x86DD:
            ip = frame[14:]
            if len(ip) < 40 or (ip[0] >> 4) != 6:
                return None
            nxt, hops = ip[6], ip[7]
            at, opts = 40, b""
            while nxt in (0, 43, 60):
                if len(ip) < at + 2:
                    return None
                ln = (ip[at + 1] + 1) * 8
                opts += ip[at:at + ln]
                nxt, at = ip[at], at + ln
            out.update(
                src="".join(f"{b:02x}" for b in ip[8:24]),
                dst="".join(f"{b:02x}" for b in ip[24:40]),
                ttl=hops,
                proto=nxt,
                opts=opts,
                body=ip[at:] if nxt == 58 else b"",
                ihl=0,
                hsum=True,
            )
            if nxt == 58 and len(ip) >= at + 4:
                pseudo = ip[24:40] + ip[8:24] + struct.pack("!I", len(ip) - at) + b"\0\0\0" + bytes([58])
                out["hsum"] = checksum16(pseudo + ip[at:]) == 0
            return out
        return None

    def seen(self):
        with self.lock:
            return list(self.frames)

    def wait_for(self, pred, seconds, since=0):
        end = time.time() + seconds
        while time.time() < end:
            got = self.seen()[since:]
            for f in got:
                if pred(f):
                    return f
            time.sleep(0.05)
        return None

    def count_of(self, pred, since=0):
        """What the machine has been seen to send since a point in the log, pumping the socket on
        the way so a phase gets the frames behind the one it stopped at (RFC 3376 §9.2, where an
        answer may be drawn out to the query's own delay)."""
        # The listener thread fills the log on its own, so this only has to wait a little for the
        # frames a phase has earned but not yet seen.
        out = []
        end = time.time() + 4
        while True:
            out = [f for f in self.seen()[since:] if pred(f)]
            if out or time.time() > end:
                return out
            time.sleep(0.1)

    # ------------------------------------------------------------- what goes out to the guest

    def raw(self, dst_mac, family, src, dst, proto, ttl, opts, body, csum_field=None):
        """One frame, as the machine on the other side of the link would put it. The IPv4 header's
        first byte carries the version and the length of what follows it, options included
        (RFC 791 §3.1), and the header checksum covers all of that."""
        if family == 4:
            ihl = 5 + len(opts) // 4
            head = struct.pack("!BBHHHBBH4s4s", (4 << 4) | ihl, 0,
                               20 + len(opts) + len(body), 0, 0x4000, ttl, proto, 0,
                               socket.inet_aton(src), socket.inet_aton(dst))
            whole = head + opts
            whole = whole[:10] + struct.pack("!H", checksum16(whole) or 0xFFFF) + whole[12:]
            frame = dst_mac + PEER_MAC + b"\x08\x00" + whole + body
        else:
            head = struct.pack("!IHBB", 6 << 28, len(opts) + len(body), proto, ttl) + \
                socket.inet_pton(socket.AF_INET6, src) + socket.inet_pton(socket.AF_INET6, dst)
            frame = dst_mac + PEER_MAC + b"\x86\xDD" + head + opts + body
        if self.sock is not None:
            self.sock.sendall(struct.pack("!I", len(frame)) + frame)

    def icmp4(self, body, src, dst, ttl=1):
        """An IGMP message: the checksum is over the message alone, and a computed zero is sent
        as all-ones (RFC 1112 §4)."""
        body = body[:2] + b"\0\0" + body[4:]
        c = checksum16(body) or 0xFFFF
        body = body[:2] + struct.pack("!H", c) + body[4:]
        self.raw(mc_mac(dst), 4, src, dst, 2, ttl, b"", body)

    def icmp6(self, body, src, dst, ttl=1, opts=b"", proto=58, mac=None):
        """An ICMPv6 message, whose checksum takes the pseudo-header (RFC 4443 §8.1)."""
        body = body[:2] + b"\0\0" + body[4:]
        c = checksum16(socket.inet_pton(socket.AF_INET6, src) +
                       socket.inet_pton(socket.AF_INET6, dst) +
                       struct.pack("!I", len(body)) + b"\0\0\0" + bytes([58]) + body) or 0xFFFF
        body = body[:2] + struct.pack("!H", c) + body[4:]
        self.raw(mac or mc_mac6(dst), 6, src, dst, proto, ttl, opts, body)

    def seal4(self, body):
        """The checksum of an IGMP message, over the message alone with the field itself zero, and
        a computed zero sent as all-ones so a filler message is never believed (RFC 1112 §4)."""
        body = body[:2] + b"\0\0" + body[4:]
        return body[:2] + struct.pack("!H", checksum16(body) or 0xFFFF) + body[4:]

    def igmp(self, dst, version, group, max_resp, alert=True, src=PEER, qi=0, flags=0):
        """An IGMP query, in the length its version has (RFC 3376 §7.1), with the Router Alert
        option versions 2 and 3 carry (RFC 3376 §9.1, RFC 2113 §4) and the source-list room a
        version 3 query has."""
        if version == 3:
            body = bytes([IGMP_QUERY, max_resp & 0xFF, 0, 0]) + socket.inet_aton(group) + \
                bytes([flags, qi, 0, 0])
        else:
            body = bytes([IGMP_QUERY, max_resp & 0xFF, 0, 0]) + socket.inet_aton(group)
        self.raw(mc_mac(dst), 4, src, dst, 2, 1,
                 ALERT if (alert and version >= 2) else b"", self.seal4(body))

    def report4(self, src, group, version=2):
        """A membership report from somebody else on the link, of version 1 or 2 (RFC 1112 §4,
        RFC 2236 §3). Version 3 has no single-group shape and needs none here."""
        t = IGMP_V2_REPORT if version == 2 else IGMP_V1_REPORT
        body = bytes([t, 100, 0, 0]) + socket.inet_aton(group)
        self.raw(mc_mac(group), 4, src, group, 2, 1, ALERT if version == 2 else b"", self.seal4(body))

    def mld(self, dst, group, max_delay_ms, alert=True, src=FE80):
        """An MLDv2 query. The delay is the whole field in milliseconds (RFC 2710 §3.4), unlike
        the code of IGMPv3 (RFC 3376 §4.1.1), and the destination of a general one is all-nodes
        while a group-specific one goes to its group (RFC 2710 §8)."""
        body = bytes([MLD_QUERY, 0, 0, 0]) + struct.pack("!HBB", max_delay_ms & 0xFFFF, 0, 0) + \
            socket.inet_pton(socket.AF_INET6, group) + b"\0\0\0\0"
        self.icmp6(body, src, dst, opts=HBH if alert else b"", proto=0 if alert else 58)

    def advertise(self, prefix="2001:db8:77::", src=FE80, dst="ff02::1"):
        """A Router Advertisement, which is how the machine gets an address of the other family at
        all (RFC 4861 §4.2, §6.3.4: a prefix option with the on-link flag and both lifetimes
        infinite, and the source a link-local one)."""
        opt = bytes([3, 4, 64, 0x40]) + struct.pack("!III", 0xFFFFFFFF, 0xFFFFFFFF, 0) + \
            socket.inet_pton(socket.AF_INET6, prefix)
        body = bytes([134, 0, 0, 0, 255, 0]) + struct.pack("!HII", 1800, 0, 0) + opt
        self.icmp6(body, src, dst, ttl=255)

    def close(self):
        self.stop = True
        self.sock.close()


class Guest:
    """One booted Wyse, on the serial line, with the Python program as its only network."""

    def __init__(self, stick, smp, netdev, keep_log):
        self.stick, self.smp, self.netdev = stick, smp, netdev
        self.out = bytearray()
        self.lock = threading.Lock()
        # "w", not "a": a run that appends to the last run's console leaves lines in the file that
        # the code being read did not write, which is how one round of this work spent days on a
        # trace that was not in the tree (the frames log beside it is already opened "wb").
        self.log = open(keep_log, "w") if keep_log else None
        self.vars = tempfile.mktemp(suffix=".fd", prefix="mcast-vars-")
        shutil.copyfile(VARS_FD, self.vars)
        cmd = [
            QEMU, "-machine", "q35", "-cpu", "max", "-m", "2G", "-smp", str(smp),
            "-display", "none", "-serial", "stdio", "-no-reboot",
            "-drive", f"if=pflash,format=raw,readonly=on,file={CODE_FD}",
            "-drive", f"if=pflash,format=raw,file={self.vars}",
            "-device", "qemu-xhci",
            "-drive", f"if=none,id=stick,format=raw,snapshot=on,file={stick}",
            "-device", "usb-storage,drive=stick,bootindex=0",
            "-netdev", netdev, "-device", f"virtio-net-pci,netdev=n0,mac={GUEST_MAC}",
        ]
        self.proc = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                     stderr=subprocess.STDOUT, start_new_session=True)
        threading.Thread(target=self._pump, daemon=True).start()

    def _pump(self):
        for chunk in iter(lambda: self.proc.stdout.read1(4096), b""):
            with self.lock:
                self.out += chunk
            if self.log:
                self.log.write(chunk.decode(errors="replace"))
                self.log.flush()

    def text(self):
        with self.lock:
            return re.sub(r"\x1b\[[0-9;]*[A-Za-z]", "", bytes(self.out).decode(errors="replace"))

    def wait(self, pattern, seconds, start=0):
        want, end = re.compile(pattern), time.time() + seconds
        while time.time() < end:
            m = want.search(self.text()[start:])
            if m:
                return start + m.start()
            if self.proc.poll() is not None:
                return -1
            time.sleep(0.05)
        return -1

    def send(self, line):
        try:
            self.proc.stdin.write((line + "\r\n").encode())
            self.proc.stdin.flush()
        except (BrokenPipeError, OSError, ValueError):
            return False
        return True

    def run(self, command, expect, why, seconds=60):
        start = len(self.text())
        self.send(command)
        at = self.wait(expect, seconds, start)
        check(at > 0, why, "" if at > 0 else f"no {expect!r} in {seconds} s")
        if at > 0:
            self.wait(PROMPT, seconds, at)
        return self.text()[start:]

    def login(self):
        if self.wait(r"bramble login: ", BOOT_TIMEOUT) < 0:
            raise SystemExit("FAIL: the machine never reached a login prompt")
        time.sleep(0.3)
        self.send("root")
        if self.wait(r"Password: ", 20) < 0:
            raise SystemExit("FAIL: no password prompt")
        self.send("root")
        if self.wait(re.escape(PROMPT), 30) < 0:
            raise SystemExit("FAIL: root could not log in")

    def close(self):
        if self.proc.poll() is None:
            self.proc.kill()
        os.unlink(self.vars)


# ------------------------------------------------------------------ the frames, one by one


def igmp_of(f, kinds):
    """The IGMP message in a frame, of one of the given types, or nothing."""
    if f["type"] != 0x0800 or f.get("proto") != 2 or not f.get("body"):
        return None
    m = f["body"]
    if not m or m[0] not in kinds:
        return None
    return m


def mld_of(f, kinds):
    if f["type"] != 0x86DD or f.get("proto") not in (58, 0) or not f.get("body"):
        return None
    m = f["body"]
    if not m or m[0] not in kinds:
        return None
    return m


def v3_groups(m):
    """The groups a version 3 report names, with the kind of each record (RFC 3376 §4.1.8)."""
    out = []
    at = 8
    for _ in range(m[7]):
        if len(m) < at + 4:
            break
        n = struct.unpack("!H", m[at + 2:at + 4])[0]
        out.append((m[at], m[at + 4:at + 8]))
        at += 8 + 4 * n
    return out


def mld2_groups(m):
    out = []
    at = 8
    for _ in range(struct.unpack("!H", m[6:8])[0]):
        if len(m) < at + 4:
            break
        n = struct.unpack("!H", m[at + 2:at + 4])[0]
        out.append((m[at], m[at + 4:at + 20]))
        at += 8 + 16 * n
    return out


_lan = None


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--stick", required=True)
    ap.add_argument("--smp", default="4")
    ap.add_argument("--keep-log", default="")
    args = ap.parse_args()
    if not os.path.exists(args.stick):
        raise SystemExit(f"no stick at {args.stick}")

    global _lan
    lan = Lan(open(args.keep_log + ".frames", "wb") if args.keep_log else None)
    _lan = lan
    netdev = f"socket,id=n0,connect=127.0.0.1:{lan.port}"
    g = Guest(args.stick, args.smp, netdev, args.keep_log)
    try:
        g.login()
        g.run(f"ifconfig eth0 {NET}2/24", "fixed address", "the interface took no address")
        g.run("echo up", "up", "the shell is not there")

        # The machine's own question for the mDNS group, which is what a browse or a resolve starts
        # with: it goes to the group's own Ethernet address (RFC 6762 §6, RFC 1112 §6.4,
        # RFC 2464 §7), and never to a router's, with the hop limit of 255 the socket asked for.
        g.run("/Applications/cmulticast.app " + GUEST, "cmulticast: ", "cmulticast did not start", 120)
        g.wait(r"cmulticast: \d+ checks, \d+ failed", 300)
        first = lan.wait_for(lambda f: f.get("proto") == 17 and f.get("dst") in ("224.0.0.251", "ff02::fb"), 10)
        check(first is not None, "the machine asked a question of its own", f"to {first['dst'] if first else '-'}")
        if first:
            want = mc_mac(first["dst"]) if first["dst"][0].isdigit() else mc_mac6(first["dst"])
            check(first["dst_mac"] == want, "with the group's own Ethernet address",
                  first["dst_mac"].hex(":"))
            check(first["dst_mac"] != PEER_MAC and first["dst_mac"][0] & 1, "which is not a router's address",
                  f"{first['dst_mac'].hex(':')} vs router {PEER_MAC.hex(':')}")
            check(first["ttl"] == 255, "and the hop limit the socket asked for", first["ttl"])

        # A version 3 query with something behind the source list: the machine answers it all the
        # same, because the RFC tells it to ignore what it does not know (RFC 3376 §4.1.10).
        mark_more = len(lan.seen())
        lan.raw(mc_mac(ALL_SYSTEMS), 4, PEER, ALL_SYSTEMS, 2, 1, ALERT,
                bytes([IGMP_QUERY, 100, 0, 0]) + socket.inet_aton("0.0.0.0") + bytes([0, 0, 0, 0]) + b"\x99\x88\x77\x66")
        lan.raw(mc_mac(ALL_SYSTEMS), 4, PEER, ALL_SYSTEMS, 2, 1, ALERT,
                bytes([IGMP_QUERY, 100, 0, 0]) + socket.inet_aton("0.0.0.0") + bytes([0, 0, 0, 0]) + b"\x99\x88\x77\x66")

        # ------------------------------------------------------------------ the join, twice
        mark = len(lan.seen())
        out = g.run(f"/Applications/cmulticast.app {GUEST}", "cmulticast: ", "cmulticast did not start", 120)
        g.wait(r"cmulticast: \d+ checks, \d+ failed", 300)
        text = g.text()
        checks_failed = re.search(r"cmulticast: (\d+) checks, (\d+) failed", text)
        check(checks_failed is not None and checks_failed.group(2) == "0", "cmulticast passed its own rows",
              checks_failed.group(0) if checks_failed else out[-200:])
        nap = lan.seen()[mark:]

        reports = [f for f in nap if igmp_of(f, {IGMP_V3_REPORT})]
        check(len(reports) >= 1, "a version 3 report of the join", f"{len(reports)}")
        if reports:
            r0 = reports[0]
            m = igmp_of(r0, {IGMP_V3_REPORT})
            check(r0["dst_mac"] == mc_mac(ALL_MCAST_ROUTERS), "to 224.0.0.22 / 01-00-5E-00-00-16",
                  r0["dst_mac"].hex(":"))
            check(r0["dst"] == ALL_MCAST_ROUTERS, "which is the address of the routers of this version", r0["dst"])
            check(r0["ttl"] == 1, "with a hop limit of one", r0["ttl"])
            check(r0["ihl"] == 24 and r0["opts"][:4] == ALERT, "with the Router Alert option, 94 04 00 00",
                  f"ihl={r0['ihl']} opts={r0['opts'].hex(':')}")
            check(r0["hsum"], "and a header whose checksum adds up")
            check(checksum16(m) == 0xFFFF or checksum16(m) == 0, "and a message whose checksum adds up",
                  hex(checksum16(m)))
            recs = v3_groups(m)
            check(len(recs) == 1 and recs[0][0] == 4, "one record, of change to exclude — the fourth of six (RFC 3376 §4.2.12)", str(recs))
            check(len(recs) == 1 and recs[0][1] == socket.inet_aton("239.12.34.56"), "of the group joined",
                  socket.inet_ntoa(recs[0][1]) if recs else "-")
            check(m[1] == 0 and m[4:8] == b"\0\0\0\1", "no reserved bits set, one group", m[:8].hex())
            check(len(m) == 8 + 8 * m[7], "and nothing beyond the one record of eight bytes (RFC 3376 §4.2.12.1)",
                  f"{len(m)} bytes")
        again = [f for f in nap if igmp_of(f, {IGMP_V3_REPORT}) and f["dst_mac"] == mc_mac(ALL_MCAST_ROUTERS)]
        check(len(again) >= 2, "and the same report again, as a join is repeated once",
              f"{len(again)} messages")

        mlds = [f for f in nap if mld_of(f, {MLD_V2_REPORT})]
        check(len(mlds) >= 1, "an MLD version 2 report of the group of the other family", f"{len(mlds)}")
        if mlds:
            m0 = mlds[0]
            check(m0["dst_mac"] == mc_mac6("ff02::16"), "to ff02::16 / 33-33-00-00-00-16",
                  m0["dst_mac"].hex(":"))
            check(m0["ttl"] == 1, "with a hop limit of one, which is what MLD messages carry (RFC 3810 §4)",
                  m0["ttl"])
            check(len(m0["opts"]) == 8 and m0["opts"][:6] == bytes([58, 0, 5, 2, 0, 0]),
                  "with a Router Alert of type 5 and value 0 in a hop-by-hop header of eight bytes (RFC 2711 §2.1)",
                  m0["opts"].hex(":"))
            check(m0["hsum"], "and a checksum that adds over the pseudo-header")
            check(len(m0["body"]) == 8 + 20 * m0["body"][7],
                  "and nothing at all behind the last record of twenty (RFC 3810 §5.2.11)",
                  f"{len(m0['body'])} bytes")
            recs = mld2_groups(m0["body"])
            check(len(recs) >= 1 and recs[0][0] == 4, "one record at least, of change to exclude (RFC 3810 §5.2.12)", str(recs[:1]))
            check(any(r[1] == socket.inet_pton(socket.AF_INET6, "ff1e::1234") for r in recs),
                  "naming the group joined")
        check(len([f for f in nap if mld_of(f, {MLD_V2_REPORT})]) >= 2, "and that report repeated once too",
              f"{len([f for f in nap if mld_of(f, {MLD_V2_REPORT})])}")

        # Nothing at all is said for the groups every host is in.
        said = [f for f in nap if igmp_of(f, {IGMP_V1_REPORT, IGMP_V2_REPORT, IGMP_V3_REPORT})
                and (f["dst"] == ALL_SYSTEMS or f["dst_mac"] == mc_mac(ALL_SYSTEMS))]
        check(not said, "and nothing is said for 224.0.0.1", f"{len(said)}")
        said = [f for f in nap if mld_of(f, {MLD_V1_REPORT}) and f["dst_mac"] == mc_mac6("ff02::1")]
        check(not said, "nor for ff02::1", f"{len(said)}")

        # ------------------------------------------------------- the frames carrying a datagram
        mdns = [f for f in nap if f.get("dst") == "224.0.0.251" and f.get("proto") == 17]
        check(mdns, "a datagram sent to the mDNS group by a socket of its own", f"{len(mdns)}")
        if mdns:
            check(mdns[0]["dst_mac"] == mc_mac("224.0.0.251"), "on the group's own Ethernet address",
                  mdns[0]["dst_mac"].hex(":"))
            check(mdns[0]["dst_mac"] != PEER_MAC, "and not the address of a router", "see the frame")
            check(mdns[0]["ttl"] == 255, "with the hop limit the socket asked for", mdns[0]["ttl"])
        six_mdns = [f for f in nap if f.get("dst_mac") == mc_mac6("ff02::fb")]
        check(six_mdns, "a datagram sent to ff02::fb", f"{len(six_mdns)}")
        if six_mdns:
            check(six_mdns[0]["dst_mac"] == mc_mac6("ff02::fb"), "on 33-33-00-00-00-fb",
                  six_mdns[0]["dst_mac"].hex(":"))

        # ------------------------------------------------------------ a query in, an answer out
        # The hold keeps three groups: two of IPv4 and one of IPv6, so that an answer can name more
        # than one group and so that one of them can be silenced without silencing the other.
        hold_at = len(lan.seen())
        mark = hold_at
        g.run(f"/Applications/cmulticast.app {GUEST} hold 210", "cmulticast: holding", "the hold did not start", 60)
        time.sleep(2)

        # q1. a version 3 general query, with the option it has to carry, ten seconds of delay.
        q1 = len(lan.seen())
        lan.igmp(ALL_SYSTEMS, 3, "0.0.0.0", 100, qi=10)
        # The answer is a state record, which is what the query asks for (MODE_IS_EXCLUDE over no
        # sources, RFC 3376 §4.2.12, §5.2 rule 1), and it is the join's own report that is not one,
        # the two being different messages however alike their headings. The delay of the query is
        # ten seconds, so up to twelve is waited.
        answer = lambda f: (lambda m: bool(m) and all(k == 2 for k, _ in v3_groups(m)))(igmp_of(f, {IGMP_V3_REPORT}))
        # In the older forms the answer of a group is one message per group, and which form it is
        # depends on the credit the link's querier last left behind (RFC 3376 §6.1, §8.1).
        answered = lambda f: f["src"] == GUEST and (answer(f) or bool(igmp_of(f, {IGMP_V2_REPORT, IGMP_V1_REPORT})))
        f = lan.wait_for(lambda f: answer(f) and f["src"] == GUEST, 18, q1)
        check(f is not None, "a general query in, and an answer out")
        if f:
            m = igmp_of(f, {IGMP_V3_REPORT})
            kinds = v3_groups(m)
            check(f["dst"] == ALL_MCAST_ROUTERS and f["dst_mac"] == mc_mac(ALL_MCAST_ROUTERS),
                  "the answer goes to the routers of version 3", f["dst"])
            check(f["ttl"] == 1 and f["ihl"] == 24, "at one hop, with the Router Alert option",
                  f"ttl {f['ttl']}, ihl {f['ihl']}")
            check(all(k == 2 for k, _ in kinds) and len(kinds) == 2,
                  "one message, two records, each the state the group is in — MODE_IS_EXCLUDE over no sources (RFC 3376 §4.2.12, §5.2 rule 1)", str(kinds))
            held = {socket.inet_ntoa(g) for _, g in kinds}
            check(held == {"239.12.34.56", "239.77.77.77"}, "and both of the groups held", str(sorted(held)))
            check(m[1] == 0 and m[4:8] == b"\0\0\0\2", "the unused byte zero on transmit and two records (RFC 3376 §4.2.2, §4.2.3)", m[:8].hex())
            check(checksum16(m) in (0, 0xFFFF), "a checksum that adds", hex(checksum16(m)))
        # q2. the same query with no Router Alert option, which is not a query (RFC 3376 §9.1).
        mark2 = len(lan.seen())
        lan.igmp(ALL_SYSTEMS, 3, "0.0.0.0", 0, alert=False)
        time.sleep(3)
        moved = lan.count_of(lambda f: igmp_of(f, {IGMP_V3_REPORT}) and f["src"] == GUEST, mark2)
        check(len(moved) == 0, "a query with no Router Alert option moves nothing", f"{len(moved)} answers")
        # q2b. a query whose IP source is the querier's own interface address, which is where a
        # query comes from (RFC 3376 §4.1, ip's own figures), the destination being the thing that
        # says it is general. A host that insisted the source be the all-systems address would stop
        # answering the routers of the world.
        mark2b = len(lan.seen())
        lan.igmp(ALL_SYSTEMS, 3, "0.0.0.0", 100, qi=10)
        f2b = lan.wait_for(lambda f: answer(f) and f["src"] == GUEST, 18, mark2b)
        check(f2b is not None, "and the same query asked again is answered again", "no answer")
        # q3. a version 2 query, which makes the machine a version 2 host while its timer runs.
        mark3 = len(lan.seen())
        lan.igmp(ALL_SYSTEMS, 2, "0.0.0.0", 100, qi=30)
        got = []
        end = time.time() + 18
        while time.time() < end and len(got) < 2:
            got = lan.count_of(lambda f: igmp_of(f, {IGMP_V2_REPORT}) and f["src"] == GUEST, mark3)
            time.sleep(0.2)
        check(len(got) >= 2, "a version 2 query, and the answer of a version 2 host", f"{len(got)} reports")
        if got:
            check({f["dst"] for f in got} == {"239.12.34.56", "239.77.77.77"},
                  "one message per group, to the group itself (RFC 2236 §3, §9)",
                  str(sorted({f["dst"] for f in got})))
            check(all(f["dst_mac"] == mc_mac(f["dst"]) for f in got), "each on its own Ethernet address",
                  " ".join(f["dst_mac"].hex(":") for f in got))
            check(all(f["ttl"] == 1 and f["ihl"] == 24 and f["opts"][:4] == b"\x94\x04\x00\x00" for f in got),
                  "at one hop, with the option version 2 carries")
            check(all(f["body"][1] == 0 for f in got),
                  "and the delay field of a report empty, as §2.2 makes the sender set it")
            check(all(checksum16(f["body"]) in (0, 0xFFFF) for f in got), "and a checksum that adds")
        # q4. the suppression the older versions still have: a version 2 query with twenty seconds
        # of delay, and somebody else's report for one of our groups inside it, which takes that
        # group's answer away and only that group's (RFC 2236 §5, RFC 2710 §4). Version 3 took the
        # suppression of host reports out altogether (RFC 3376 appendix A.2), which is what the
        # next row checks.
        mark4 = len(lan.seen())
        lan.igmp(ALL_SYSTEMS, 2, "0.0.0.0", 200, qi=30)
        lan.report4("192.168.77.9", "239.12.34.56")
        time.sleep(26)
        quiet = lan.count_of(lambda f: igmp_of(f, {IGMP_V2_REPORT}) and f["src"] == GUEST
                             and f["dst"] == "239.12.34.56", mark4)
        loud = lan.count_of(lambda f: igmp_of(f, {IGMP_V2_REPORT}) and f["src"] == GUEST
                            and f["dst"] == "239.77.77.77", mark4)
        check(len(quiet) == 0, "another host's report silences this one's for that group",
              f"{len(quiet)} answers, where q3 got {len(got)}")
        check(len(loud) >= 1, "and only for that group: the other is still answered",
              f"{len(loud)}")
        # q4b. the S flag, which asks routers and not hosts to skip their timer work (RFC 3376
        # §4.1.5). A host that read it as its own silence would stop being believed by the querier
        # and would lose the traffic it joined for, so the answer goes out as though it were clear.
        mark4b = len(lan.seen())
        q4b = len(lan.seen())
        lan.igmp(ALL_SYSTEMS, 3, "0.0.0.0", 100, qi=30, flags=0x08)
        time.sleep(18)
        loud = lan.count_of(answered, q4b)
        check(len(loud) >= 1, "a query with the S flag set is answered all the same (RFC 3376 §4.1.5)",
              f"{len(loud)} answers")
        # p1. one of the two sockets that hold the same group lets go. A reference is not a
        # membership: the machine listens to a group while any socket holds it, and a link that is
        # told about a change that did not happen is a link being lied to (RFC 3376 §8.1, §8.2,
        # RFC 3678 §5.1). So nothing goes out, and the next general query is answered with both
        # groups as it was before.
        g.wait(r"cmulticast: one socket let go", 30)
        p1 = len(lan.seen())
        time.sleep(4)
        said = [f for f in lan.seen()[p1:] if igmp_of(f, set()) or mld_of(f, set())]
        check(not said, "the first of the two to close says nothing on the wire", f"{len(said)} messages")
        lan.igmp(ALL_SYSTEMS, 3, "0.0.0.0", 100, qi=30)
        f = lan.wait_for(answered, 18, p1)
        check(f is not None, "and the group it held is answered for after it, the other socket being there",
              "no answer to a general query")
        if f and f.get("body", b"")[:1] == bytes([IGMP_V3_REPORT]):
            held = {socket.inet_ntoa(g) for _, g in v3_groups(igmp_of(f, {IGMP_V3_REPORT}))}
            check(held == {"239.12.34.56", "239.77.77.77"}, "both of them, as though nothing had happened",
                  str(sorted(held)))

        # q5. the same for the other family: an MLDv2 general query, whose answer must carry the
        # IPv6 group, and one with no Router Alert option, which is not a query at all (RFC 3810
        # §7.1, §6.2). The delay is the field of §5.1.3, in milliseconds.
        mark5 = len(lan.seen())
        lan.mld(ALL_NODES6, "::", 5000)
        f = lan.wait_for(lambda f: mld_of(f, {MLD_V2_REPORT}) and mld2_groups(f["body"])
                         and any(k == 2 for k, _ in mld2_groups(f["body"])), 18, mark5)
        check(f is not None, "an MLDv2 query in, and the answer of a version 2 listener")
        if f:
            recs = mld2_groups(f["body"])
            check(f["dst"] == "ff020000000000000000000000000016" and f["dst_mac"] == mc_mac6("ff02::16"),
                  "the answer goes to all MLDv2 listeners (RFC 3810 §5.2, §9.3)", f["dst"])
            check(any(g == socket.inet_pton(socket.AF_INET6, "ff1e::1234") for _, g in recs),
                  "and names the group held, as the state it is in", str(recs))
            check(f["opts"][:8] == HBH, "with the Router Alert option of RFC 2711 §2.1 in a hop-by-hop header",
                  f["opts"][:8].hex(":"))
            check(f["ttl"] == 1, "at a hop limit of one (RFC 3810 §4)", f["ttl"])
            check(f["hsum"] is True, "and a checksum that adds over the pseudo-header (RFC 3810 §5.2.2)")
        mark5b = len(lan.seen())
        lan.mld(ALL_NODES6, "::", 10, alert=False)
        time.sleep(4)
        moved = lan.count_of(lambda f: mld_of(f, {MLD_V2_REPORT}) and any(k == 2 for k, _ in mld2_groups(f["body"])), mark5b)
        check(len(moved) == 0, "an MLD query with no Router Alert option moves nothing (RFC 3810 §7.1)",
              f"{len(moved)} answers")
        # q6. a version 1 query, which is the credit that makes the next goodbye an MLDv1 Done.
        mark6 = len(lan.seen())
        lan.icmp6(bytes([MLD_QUERY, 0, 0, 0, 0, 200, 0, 0]) + bytes(16), FE80, ALL_NODES6,
                  opts=HBH, proto=0)
        f = lan.wait_for(lambda f: mld_of(f, {MLD_V1_REPORT}), 18, mark6)
        check(f is not None, "an MLDv1 query in, and the answer of a version 1 querier's host (RFC 2710 §8.1, RFC 3810 §8.2.1)")
        if f:
            check(f["dst_mac"] == mc_mac6("ff1e::1234"), "an MLDv1 report goes to the group it names (RFC 2710 §4)",
                  f["dst_mac"].hex(":"))
        # q7. the end of the hold, and the goodbyes. The suppressed group has been claimed by
        # somebody else, so unsaying it is nothing to say; the other one is ours to unsay. The IPv6
        # group is untouched by a credit of the other family and says goodbye as MLDv2 (RFC 3376
        # §7.2.1, RFC 3810 §8.2.1).
        g.wait(r"cmulticast: released", 120)
        byes = lan.count_of(lambda f: igmp_of(f, {IGMP_V2_LEAVE}) and f["src"] == GUEST, hold_at)
        # Both of the socket's groups are finished with at the end of the hold, and each is unsaid on
        # its own (RFC 2236 §2, §3). The group another host silenced was taken back by the answer of
        # our own that came after it, so it is ours to unsay too (RFC 2236 §6).
        check(len(byes) == 2, "one Leave Group per group of the socket that closed", f"{len(byes)}")
        if byes:
            check(byes[0]["dst"] == ALL_ROUTERS and byes[0]["dst_mac"] == mc_mac(ALL_ROUTERS),
                  "to all-routers / 01-00-5E-00-00-02 (RFC 2236 §6)", byes[0]["dst"])
            check({f["body"][4:8] for f in byes} == {socket.inet_aton("239.77.77.77"), socket.inet_aton("239.12.34.56")},
                  "naming the two groups that are finished with",
                  " ".join(sorted(socket.inet_ntoa(f["body"][4:8]) for f in byes)))
            check(byes[0]["ttl"] == 1 and byes[0]["ihl"] == 24, "at one hop, with the option")
            check(checksum16(byes[0]["body"]) in (0, 0xFFFF), "and a checksum that adds")
        mldbyes = [f for f in lan.seen()[hold_at:] if mld_of(f, {MLD_V1_DONE}) and f["dst"] == "ff020000000000000000000000000002"]
        done = [f for f in lan.seen()[hold_at:] if mld_of(f, {MLD_V2_REPORT})
                and any(k == 3 for k, _ in mld2_groups(mld_of(f, {MLD_V2_REPORT})))]
        check(bool(mldbyes) or bool(done),
              "the IPv6 group is said goodbye to, in the form its family is on", f"{len(mldbyes)} Done, {len(done)} v2")
        if mldbyes:
            check(mldbyes[0]["dst_mac"] == mc_mac6("ff02::2"), "to all-routers (RFC 2710 §7)",
                  mldbyes[0]["dst_mac"].hex(":"))
            # The address of an MLD message begins at the eighth octet, behind the two of Maximum
            # Response Delay and the two of Reserved that a Done carries empty (RFC 2710 §3, §3.4).
            check(mldbyes[0]["body"][8:24] == socket.inet_pton(socket.AF_INET6, "ff1e::1234"),
                  "naming the group that is finished with", mldbyes[0]["body"].hex(":"))
            check(mldbyes[0]["hsum"] is True, "and a checksum that adds")
        v3byes = [f for f in lan.seen()[hold_at:] if igmp_of(f, {IGMP_V3_REPORT})
                  and any(k == 3 for k, _ in v3_groups(igmp_of(f, {IGMP_V3_REPORT})))]
        check(not v3byes,
              "no version 3 goodbye while a version 2 querier is believed to be out there",
              f"{len(v3byes)}")
        g.run("echo done", "done", "the machine is still there")
        g.send("poweroff")
        time.sleep(3)
    finally:
        g.close()
        lan.close()

    bad = [r for r in rows if not r[0]]
    print(f"\n{len(rows)} checks, {len(bad)} failed")
    for _, what, why in bad:
        print(f"  FAIL {what}: {why}")
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
