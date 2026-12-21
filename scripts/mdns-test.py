#!/usr/bin/env python3
"""The name of the machine on the wire: what a node claiming `bramble.local` actually sends.

Usage: python3 -I scripts/mdns-test.py --stick STICK.img [--smp 4] [--keep-log FILE]

The machine is the everyday stick, whose firmware carries the multicast name service,
`mdnsd`, and the network is a Python program on the other end of `-netdev socket`: every
Ethernet frame the guest sends arrives here as one datagram, and a frame written back
arrives in the guest as though another host had put it on the wire. The two ends speak
a different implementation of the format: the guest's is the codec the daemon runs, and
the host's is this script's own parser and writer, which understands no more than the
RFCs (6762, 6763, 1035) allow. A reply the host parser does not understand is a reply
the format does not carry.

The questions, in the order the frames are asked of them:

  the joining of the group   the join of the group is an IGMP version 3 Membership
                             Report (RFC 3376 4.1.8) to 224.0.0.22 from the machine's
                             own address, with the group and the source behind it.
  the asking of the name     before the name is used, it is asked about: a question for
                             the name of the type that is everything, and the records
                             it proposes, with no time to live, behind it (RFC 6762 8.1).
  the claiming of the name   the name is announced with its time to live, the address
                             the machine actually stands on behind the A record, and
                             the frame to the group's own Ethernet address (RFC 1112 6.4).
  the answer to a question   a question for the name, to the group and to the node
                             alone, is answered with the record, and the answer to the
                             one asked alone goes back to the asker alone (RFC 6762 5.4,
                             11).
  the silence that is owed   a question for a name the node does not hold draws no
                             answer.
  the services               the service is where its daemon says it is: the record
                             behind each service names the port the daemon wrote when
                             it started, and the one that is not started is not
                             answered.
  the rough shape of the wire  a datagram that is not the shape is not believed, and
                             the node is still there to answer after it.
  the leaving of the name    the node told to leave sends its last word for each
                             record it claimed, with no time to live, and the name is
                             not answered after (RFC 6762 10.1).
"""

import argparse
import os
import re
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
GUEST_MAC_B = bytes.fromhex("525400123456")
GUEST = "192.0.2.2"
PEER = "192.0.2.1"
PEER_MAC = bytes.fromhex("020002000201")
NET = "192.0.2."
GROUP = "224.0.0.251"
PORT = 5353
HOST = "bramble"
VNC_PW = "Lodowka1234"  # at least eight, of which the first eight count
# The boot runs under emulation, and the machine it runs on may be busy with other things;
# the wait is generous, because a slow boot is a long one, not a broken one.
BOOT_TIMEOUT = 1800
PROMPT = "root@bramble:~# "

# The types the format gives (RFC 1035 3.2.3, RFC 6763 7, 8, 9).
A, PTR, TXT, AAAA, SRV, ANY = 1, 12, 16, 28, 33, 255
IN, QU = 1, 0x8000
QR, AA, RA = 0x8000, 0x0400, 0x0080
QUESTION_FLAGS = 0
# The flags a response carries are the one that was asked and the one that is authority,
# and nothing else: the recursion bit is a plain-DNS thing the answer of the network's
# names does not take (RFC 6762 18.7).
RESPONSE_FLAGS = QR | AA
NSEC = 47

# The kinds the service offers, and where each daemon writes the port it took.
SLOTS = [
    ("_rfb._tcp", "/root/.vnc/port"),
    ("_ssh._tcp", "/root/.dropbear/port"),
    ("_sftp-ssh._tcp", "/root/.dropbear/port"),
]

rows = []


def brief(f):
    """A one-line account of a frame, for a failing row."""
    if f.get("proto") == 17 and f.get("dst") == GROUP:
        return f"udp {f['src']}:{f.get('sport')}->{f['dst']}:{f.get('dport')} {f.get('bytes', 0)}b"
    m = igmp_of(f)
    if m is not None:
        groups = v3_groups(m) if m[0] == 0x22 else ""
        return f"igmp {m[0]:#04x} from {f.get('src', '')} {groups} len{len(m)}"
    return ""


def check(ok, what, evidence=""):
    rows.append((bool(ok), what, str(evidence)))
    if not ok and _lan is not None:
        for f in _lan.seen()[-10:]:
            b = brief(f)
            if b:
                print(f"     saw {b}", flush=True)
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
    one is zero, above 01-00-5E (RFC 1112 6.4)."""
    b = socket.inet_aton(ip)
    return bytes([0x01, 0x00, 0x5E, b[1] & 0x7F, b[2], b[3]])


_lan = None


# ------------------------------------------------------------------ the link


class Lan:
    """The other end of the link: a wall that reads frames and puts some back.

    QEMU's `socket` netdev is a TCP connection with a four-byte length in front of every
    frame, which is the only way to see a guest's own multicast frames at all: `user` mode
    answers them itself, and the UDP form of `socket` delivered nothing in either direction
    here. QEMU connects to us, so we listen.
    """

    def __init__(self, rawlog=None):
        self.serv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        self.serv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        self.serv.bind(("127.0.0.1", 0))
        self.serv.listen(1)
        self.port = self.serv.getsockname()[1]
        self.sock = None
        self.rawlog = rawlog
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
        nudge = bytes([0xFF] * 6) + PEER_MAC + bytes([0xAA, 0xAA]) + bytes(56)
        while not self.stop and not self.frames:
            try:
                self.sock.sendall(struct.pack("!I", len(nudge)) + nudge)
            except OSError:
                return
            time.sleep(1.0)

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
                if len(frame) >= 14:
                    f = self.decode(bytes(frame))
                    if f is not None:
                        with self.lock:
                            self.frames.append(f)
                        if f.get("type") == 0x0806 and f.get("arp_op") == 1 and f.get("src") == GUEST:
                            self.arp(2, f.get("dst") or PEER)

    def decode(self, frame):
        eth_type = struct.unpack("!H", frame[12:14])[0]
        out = {"dst_mac": frame[0:6], "src_mac": frame[6:12], "type": eth_type}
        if eth_type == 0x0800:
            ip = frame[14:]
            if len(ip) < 20 or (ip[0] >> 4) != 4:
                return None
            ihl = (ip[0] & 15) * 4
            total = struct.unpack("!H", ip[2:4])[0]
            body = ip[ihl:total]
            out.update(
                src=socket.inet_ntoa(ip[12:16]),
                dst=socket.inet_ntoa(ip[16:20]),
                ttl=ip[8],
                proto=ip[9],
                hsum=checksum16(ip[:ihl]) == 0,
            )
            if out["proto"] == 17 and len(body) >= 8:
                sport, dport, ulen, uck = struct.unpack("!HHHH", body[:8])
                out.update(sport=sport, dport=dport, udp_len=ulen, udp_cksum=uck)
                out["udp_cksum_ok"] = uck == 0 or self._udp_cksum(ip, body)
            out["body"] = body
            return out
        if eth_type == 0x0806:
            p = frame[14:]
            if len(p) < 28:
                return None
            op = struct.unpack("!H", p[6:8])[0]
            out.update(arp_op=op,
                       src=socket.inet_ntoa(p[14:18]),
                       dst=socket.inet_ntoa(p[24:28]))
            return out
        return None

    def _udp_cksum(self, ip, body):
        pseudo = ip[12:16] + ip[16:20] + b"\x00" + bytes([17]) + bytes([len(body) >> 8, len(body) & 0xFF])
        # The one's-complement sum over the pseudo-header and the segment, the checksum
        # included, is all ones when the segment is right, and the complement of all ones
        # is zero (RFC 768 3).
        return checksum16(pseudo + body) == 0

    def seen(self):
        with self.lock:
            return list(self.frames)

    def wait_for(self, pred, seconds, since=0):
        end = time.time() + seconds
        while time.time() < end:
            for f in self.seen()[since:]:
                if pred(f):
                    return f
            time.sleep(0.05)
        return None

    # ------------------------------------------------------------- what goes out to the guest

    def raw(self, dst_mac, src, dst, proto, ttl, body):
        """One frame, as the machine on the other side of the link would put it."""
        head = struct.pack("!BBHHHBBH4s4s", 0x45, 0, 20 + len(body), 0, 0x4000, ttl, proto, 0,
                           socket.inet_aton(src), socket.inet_aton(dst))
        head = head[:10] + struct.pack("!H", checksum16(head) or 0xFFFF) + head[12:]
        frame = dst_mac + PEER_MAC + b"\x08\x00" + head + body
        if self.sock is not None:
            self.sock.sendall(struct.pack("!I", len(frame)) + frame)

    def udp4(self, dst_ip, dport, payload, sport=PORT, src=PEER, ttl=64):
        """A UDP datagram to the guest, the header checksum over the pseudo-header (RFC 768 3)."""
        head = struct.pack("!HHHH", sport, dport, 8 + len(payload), 0)
        pseudo = socket.inet_aton(src) + socket.inet_aton(dst_ip) + b"\x00" + bytes([17]) + \
            struct.pack("!H", 8 + len(payload))
        # The one's complement of the one's-complement sum; zero is not sent, because zero
        # means the checksum was not computed (RFC 768 3).
        c = checksum16(pseudo + head + payload) or 0xFFFF
        head = head[:6] + struct.pack("!H", c) + head[8:]
        self.raw(GUEST_MAC_B if dst_ip != GROUP else mc_mac(GROUP), src, dst_ip, 17, ttl, head + payload)

    def arp(self, op, target=PEER):
        """One address-resolution answer from the side of the wire the guest cannot see: the
        guest asks who is at an address, and the answer carries the address's Ethernet form,
        so a name it is waiting on is found (RFC 826). The asker is the node itself."""
        tmac = PEER_MAC if target == PEER else GUEST_MAC_B
        # The kernel's own ARP frames carry the protocol type as the bytes 8, 0 (0x0800),
        # and only that shape is believed (net/mod.rs arp_send and arp_input); the test
        # answers the way the machine asks, so it sends the same shape.
        body = struct.pack("!HHBBH6s4s6s4s", 1, 0x0800, 6, 4, op, tmac,
                           socket.inet_aton(target), GUEST_MAC_B, socket.inet_aton(GUEST))
        frame = GUEST_MAC_B + tmac + b"\x08\x06" + body
        if self.sock is not None:
            self.sock.sendall(struct.pack("!I", len(frame)) + frame)

    def close(self):
        self.stop = True
        if self.sock is not None:
            self.sock.close()


# ------------------------------------------------------------------ the machine


class Guest:
    """One booted Wyse, on the serial line, with the Python program as its only network."""

    def __init__(self, stick, smp, netdev, keep_log):
        self.stick, self.smp, self.netdev = stick, smp, netdev
        self.out = bytearray()
        self.lock = threading.Lock()
        self.log = open(keep_log, "w") if keep_log else None
        self.vars = tempfile.mktemp(suffix=".fd", prefix="mdns-vars-")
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

    def send_raw(self, line):
        """Exactly these bytes, the line ending the caller's to choose. The reader of a
        secret stops at the carriage return and never reads the line feed that follows it,
        so the word and its twin end there, and no stray byte is left for the next read."""
        try:
            self.proc.stdin.write(line.encode())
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


# ------------------------------------------------------------------ the format


def igmp_of(f, kinds=(0x11, 0x12, 0x16, 0x17, 0x22)):
    """The IGMP message in a frame, of one of the given types, or nothing."""
    if f["type"] != 0x0800 or f.get("proto") != 2 or not f.get("body"):
        return None
    m = f["body"]
    if not m or m[0] not in kinds:
        return None
    return m


def v3_groups(m):
    """The groups a version 3 report names, with the kind of each record (RFC 3376 4.1.8)."""
    out = []
    if len(m) < 8:
        return out
    n = struct.unpack("!H", m[6:8])[0]
    at = 8
    for _ in range(n):
        if len(m) < at + 4:
            break
        rec = m[at]
        g = m[at + 4:at + 8]
        out.append((rec, socket.inet_ntoa(g)))
        nsrc = struct.unpack("!H", m[at + 2:at + 4])[0]
        at += 8 + 4 * nsrc
    return out


def wname(out, name):
    """A name, label by label, the way the header writes it (RFC 1035 3.3)."""
    for lab in name.lower().split("."):
        b = lab.encode("utf-8")[:63]
        out.append(len(b))
        out.extend(b)
    out.append(0)


def mquery(name, qtype=ANY, qu=False):
    """A question, in the header the format gives it: nothing asked, recursion not wanted
    (RFC 6762 5). The unicast bit, when the asker wants the answer to itself alone."""
    out = bytearray()
    out += struct.pack("!HHHHHH", 0, QUESTION_FLAGS, 1, 0, 0, 0)
    wname(out, name)
    out += struct.pack("!HH", qtype, IN | (QU if qu else 0))
    return bytes(out)


def probe_claim(name, value, ttl=3600):
    """A probe, the way a machine sends one: the question with the unicast bit, and the
    claim it proposes in the authority, with the ordinary time to live, not zero (RFC
    6762 8.1, 8.2)."""
    out = bytearray()
    out += struct.pack("!HHHHHH", 0, QR, 1, 0, 1, 0)
    wname(out, name)
    out += struct.pack("!HH", A, IN | QU)
    wname(out, name)
    out += struct.pack("!HHIH", A, IN, ttl, 4)
    out += socket.inet_aton(value)
    return bytes(out)


def claim(name, value, ttl=120):
    """The answer that says the name is taken: a record with a time to live, and the
    unicast bit on its class, and no question at all in it (RFC 6762 8.2, 18.7)."""
    out = bytearray()
    out += struct.pack("!HHHHHH", 0, RESPONSE_FLAGS, 0, 1, 0, 0)
    wname(out, name)
    out += struct.pack("!HHIH", A, IN | QU, ttl, 4)
    out += socket.inet_aton(value)
    return bytes(out)


def lquery(name, qtype=A, qu=False, ident=0):
    """A plain question from a client of its own, with the id of its ask (RFC 6762 6.7)."""
    out = bytearray()
    out += struct.pack("!HHHHHH", ident, 0, 1, 0, 0, 0)
    wname(out, name)
    out += struct.pack("!HH", qtype, IN | (QU if qu else 0))
    return bytes(out)


def query_known(name, value, ttl):
    """A question for the name that carries, in the place of the answers, the one the
    asker says it already holds, with the time to live it is left with (RFC 6762 7)."""
    out = bytearray()
    out += struct.pack("!HHHHHH", 0, 0, 1, 1, 0, 0)
    wname(out, name)
    out += struct.pack("!HH", A, IN)
    wname(out, name)
    out += struct.pack("!HHIH", A, IN, ttl, 4)
    out += socket.inet_aton(value)
    return bytes(out)


def read_name(buf, at, hops=0):
    """A name at `at`, the pointers following back only, no more than 32 of them
    (RFC 1035 4.1.4, RFC 6762 2.2). The answer is the name and the place the holder
    continues."""
    out = []
    c = at
    while True:
        if at >= len(buf):
            raise ValueError("the name runs out of the packet")
        l = buf[at]
        if l & 0xC0 == 0xC0:
            if at + 1 >= len(buf):
                raise ValueError("a pointer without its second byte")
            ptr = ((l & 0x3F) << 8) | buf[at + 1]
            if ptr > at:
                raise ValueError("a pointer that runs forward")
            hops += 1
            if hops > 32:
                raise ValueError("the pointers never settle")
            c = at + 2
            at = ptr
            continue
        if l == 0:
            return (".".join(out), max(c, at + 1))
        if l > 63:
            raise ValueError(f"a label of {l} octets")
        end = at + 1 + l
        if end > len(buf):
            raise ValueError("a label beyond the end of the packet")
        out.append(buf[at + 1:end].decode("latin-1").lower())
        c = max(c, end)
        at = end


def mparse(data):
    """A packet, the way the reader of the format must read it (RFC 6762 2, 13)."""
    if len(data) < 12:
        raise ValueError("short of the twelve header bytes")
    if len(data) > 9000:
        raise ValueError("over the nine thousand the wire allows")
    ident = struct.unpack("!H", data[0:2])[0]
    flags, qd, an, ns, ar = struct.unpack("!HHHHH", data[2:12])
    if qd > 256 or an + ns + ar > 1024:
        raise ValueError("a count no packet of this size can keep")
    at = 12
    questions = []
    for _ in range(qd):
        name, at = read_name(data, at)
        if at + 4 > len(data):
            raise ValueError("a question without its type and class")
        qt, qc = struct.unpack("!HH", data[at:at + 4])
        questions.append((name, qt, qc))
        at += 4
    secs = {"answers": an, "authority": ns, "additional": ar}
    # The id the ask carried, kept so the conventional unicast reply that repeats it may be
    # checked (RFC 6762 6.7); the reserved zero of a packet the service itself puts out.
    out = {"id": ident, "flags": flags, "questions": questions, "answers": [], "authority": [], "additional": []}
    for _ in range(an + ns + ar):
        name, at = read_name(data, at)
        if at + 10 > len(data):
            raise ValueError("the record runs out of the packet")
        # The record's head is the type, the class, the four-byte time to live, the two-byte
        # length (RFC 1035 4.1.3): ten bytes, not twelve.
        rt, cl, ttl, rdlen = struct.unpack("!HHIH", data[at:at + 10])
        at += 10
        if at + rdlen > len(data):
            raise ValueError("the record's data runs past the end of the packet")
        body = data[at:at + rdlen]
        rdata = body
        if rt == A and rdlen == 4:
            rdata = socket.inet_ntoa(body)
        elif rt == AAAA and rdlen == 16:
            rdata = socket.inet_ntop(socket.AF_INET6, body)
        elif rt == PTR and rdlen > 0:
            tgt, _ = read_name(data, at)
            rdata = tgt
        elif rt == SRV and rdlen >= 6:
            prio, weight, port = struct.unpack("!HHH", body[:6])
            tgt, _ = read_name(data, at + 6)
            rdata = (prio, weight, port, tgt)
        elif rt == TXT:
            rdata = body
        elif rt == NSEC:
            # The next name the one that is not there comes after, and the mark of the
            # types the name does hold (RFC 6762 6.1, 6.3).
            nxt, end = read_name(data, at)
            rdata = (nxt, list(data[end:at + rdlen]))
        rec = (name, rt, cl, ttl, rdata)
        for k in ("answers", "authority", "additional"):
            if len(out[k]) < secs[k]:
                out[k].append(rec)
                break
            secs[k] = max(0, secs[k] - 1)
        at += rdlen
    if at != len(data):
        raise ValueError("bytes left over at the end of the packet")
    return out


def mdns_packets(frames, want="response"):
    """The mDNS packets among the frames, each as the reader of the format reads it, with the
    frame it came in beside it. A frame the reader does not understand is not a packet."""
    out = []
    for f in frames:
        p = mdns_from(f, want)
        if p is not None:
            out.append((f, p))
    return out


def records_named(p, name, rtype=None):
    """The records of a parsed packet, in any of its sections, for one name and type."""
    out = []
    for sec in ("answers", "authority", "additional"):
        for r in p[sec]:
            if r[0] == name and (rtype is None or r[1] == rtype):
                out.append(r)
    return out


def mdns_from(f, want="response", dport=PORT):
    """The mDNS in a frame, as the format reads it, or nothing: the port on both sides, the
    checksum right, and the kind of packet the check wants (RFC 768 3, RFC 6762 2). The port
    the packet is answered to is the one the check names, because the answer to a question
    asked from a client of its own goes back to that client's own port, not to the group's
    (RFC 6762 6.7)."""
    if f.get("proto") != 17 or f.get("sport") != PORT or f.get("dport") != dport:
        return None
    if f.get("udp_cksum_ok") is False:
        return None
    body = f.get("body", b"")
    if len(body) < 8:
        return None
    udp_len = f.get("udp_len", len(body))
    if udp_len < 8 or udp_len - 8 > len(body) - 8:
        return None
    payload = body[8:8 + udp_len - 8]
    try:
        p = mparse(payload)
    except ValueError:
        return None
    flags = p["flags"]
    if want == "response" and not (flags & QR):
        return None
    if want == "question" and flags & QR:
        return None
    return p


# ------------------------------------------------------------------ the test


def ports_on(text):
    """The port each daemon wrote down when it started, or nothing where the file is not
    there: `22` and an empty side, divided by the dash the command put between them."""
    seg = text.split("echo --", 1)
    seg = seg[1] if len(seg) > 1 else ""
    seg = seg.split(PROMPT, 1)[0]
    left, _, right = seg.partition("--")
    def one(s):
        for ln in s.splitlines():
            ln = ln.strip()
            if ln.isdigit():
                return int(ln)
        return None
    return {"dropbear": one(left), "vnc": one(right)}


def _sched_cpu(g, pid):
    """The CPU the daemon has spent, in the number the system keeps for it (/proc/.../schedstat)."""
    out = _cmd(g, f"cat /proc/{pid}/schedstat", settle=0, per=30)
    for ln in out.splitlines():
        ln = ln.strip()
        parts = ln.split()
        if len(parts) >= 2 and all(p.isdigit() for p in parts):
            return int(parts[0]) / 1e6
    return 0


def _replies(lan, since, name, rtype, ttl_min=0, ttl_max=None, unique=False, seconds=30):
    """The first response the node puts on the group since `since`, carrying a record of the
    name and type with the time to live the check wants, or nothing. The reader of the
    format is the one that decides what a packet is (RFC 6762 2, 13)."""
    end = time.time() + seconds
    while time.time() < end:
        for f in lan.seen()[since:]:
            if f.get("src") != GUEST or f.get("dst") != GROUP:
                continue
            if f.get("sport") != PORT or f.get("dport") != PORT:
                continue
            p = mdns_from(f, "response")
            if p is None:
                continue
            for (n, rt, cl, ttl, rdata) in records_named(p, name, rtype):
                if ttl < ttl_min:
                    continue
                if ttl_max is not None and ttl > ttl_max:
                    continue
                if unique and not (cl & 0x8000):
                    continue
                return (f, (n, rt, cl, ttl, rdata))
        time.sleep(0.05)
    return (None, None)


def _cmd(g, line, settle=3, per=40):
    """Send a command and wait for its line to come back. It does not gate on what the command
    printed, and it does not write a row, so a command that says little is not a failure: the
    consequence is read from the wire, where it lives."""
    start = len(g.text())
    g.send(line)
    g.wait(r"root@bramble", per, start)
    if settle:
        time.sleep(settle)
    return g.text()[start:]


def _wait_pid(g, rounds=180, per=15):
    """The daemon's number once it stands in the process table, or nothing. The boot runs under
    emulation, so the wait is on the table, not on a clock. It asks by sending, not by the line
    the command happens to print, and it writes no row on the rounds that come up empty."""
    for _ in range(rounds):
        start = len(g.text())
        g.send("pgrep -f mdnsd")
        g.wait(r"root@bramble", per, start)
        seg = g.text()[start:]
        for ln in seg.splitlines():
            ln = ln.strip()
            if ln.isdigit():
                return int(ln)
        time.sleep(2)
    return None


def set_vnc_password(g, password, per=60):
    """Set the screen-sharing password at the terminal, the way the daemon will read it back:
    the word, and its twin, across the line. The daemon stands on the password file, not on the
    word, so this writes no row; the proof is that the server stands up and answers, which the
    wire carries."""
    start = len(g.text())
    # The command ends at the carriage return, and nowhere else: the line reader takes the
    # return and leaves the line feed behind, and the reader of the secret would take that feed
    # for the end of the word. So the command and the word end where the reader of the word ends.
    g.send_raw("vncpasswd\r")
    off = g.wait("New password: ", per, start)
    if off < 0:
        return False
    g.send_raw(password + "\r")
    off = g.wait("Type it again: ", per, off)
    if off < 0:
        return False
    g.send_raw(password + "\r")
    off = g.wait(re.escape("the password was changed"), per, off)
    if off < 0:
        return False
    g.wait(r"root@bramble", per, off)
    return True


def is_probe(f):
    """A packet the node sends to the group that is the asking of a name: a question for
    a name of the network, and a proposal in the place of the authority (RFC 6762 8.1).
    The one that browses has no proposal, and that is how the asking is told from it."""
    if f.get("dst") != GROUP or f.get("src") != GUEST:
        return False
    p = mdns_from(f, "question")
    if p is None or not p["questions"] or not p["authority"]:
        return False
    return any(n.endswith(".local") for n, t, c in p["questions"])


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--stick", required=True, help="the stick image to boot")
    ap.add_argument("--smp", type=int, default=4)
    ap.add_argument("--keep-log", default=None)
    args = ap.parse_args()
    if not os.path.exists(args.stick):
        raise SystemExit(f"no stick at {args.stick}")
    if not os.path.exists(CODE_FD):
        raise SystemExit(f"no firmware at {CODE_FD}")
    if args.keep_log is None:
        args.keep_log = os.path.join(os.path.dirname(os.path.abspath(__file__)),
                                     "..", "build", "wyse", "mdns-test.log")
    os.makedirs(os.path.dirname(os.path.abspath(args.keep_log)), exist_ok=True)

    frame_log = open(args.keep_log + ".frames", "wb")
    lan = Lan(frame_log)
    global _lan
    _lan = lan
    netdev = f"socket,id=n0,connect=127.0.0.1:{lan.port}"
    g = Guest(args.stick, args.smp, netdev, args.keep_log)

    try:
        g.login()
        print("the machine is up and the root has its line", flush=True)

        pid = _wait_pid(g)
        check(pid is not None, "the name service stands in the process table",
              "no mdnsd in the process table in the time allowed")

        # The address comes in after the machine is up, the way DHCP would give it, and
        # the telling of the name is measured from that moment: the node must be on the
        # wire long before the once-a-minute look.
        t_addr = time.time()
        _cmd(g, f"ifconfig eth0 {NET}2/24", settle=2)

        def joined_group(f):
            m = igmp_of(f)
            if m is None or f.get("dst") != "224.0.0.22" or f.get("src") != GUEST:
                return False
            return any(t in (0x03, 0x04) and grp == GROUP for t, grp in v3_groups(m))

        fg = lan.wait_for(joined_group, 90)
        check(fg is not None, "the group for the network's names is on the wire",
              "no version 3 report for the group in the time allowed")

        fp = lan.wait_for(is_probe, 90)
        check(fp is not None, "the name it proposes is the asking on the wire, before it is used",
              "no asking of the name in the time allowed")

        # The telling, timed from the address: it is the answer to the asking, with the
        # value the address gives, the mark of the one that is unique, and the ordinary
        # life of the record (RFC 6762 8.1, 8.3).
        since = len(lan.seen())
        _, rec = _replies(lan, since, f"{HOST}.local", A, ttl_min=1, unique=True, seconds=120)
        t_ann = time.time()
        delta = t_ann - t_addr
        check(rec is not None, "the name is on the wire after the address comes in",
              "the node was not telling its name in the time allowed")
        check(rec is not None and rec[4] == GUEST,
              "the value the name holds is the address of the node",
              f"the value is {rec[4] if rec is not None else None}, not {GUEST}")
        check(rec is not None and rec[3] > 0,
              "the life of the record is the ordinary one, not the goodbye",
              f"the life is {rec[3] if rec is not None else None}")
        check(delta < 25,
              "the name is on the wire soon after the address comes, not at the minute look",
              f"{delta:.0f} s after the address")

        # The asking of the name by one on the wire: the answer is on the group, the
        # header is the one the format gives and nothing else, and the answer does not
        # carry the asking in it: it is a set of records, not an echo (RFC 6762 6, 18.7).
        since = len(lan.seen())
        lan.udp4(GROUP, PORT, mquery(f"{HOST}.local", A))
        f, rec = _replies(lan, since, f"{HOST}.local", A, ttl_min=1, seconds=30)
        check(rec is not None, "one who asks the name gets the answer on the group",
              "the node did not answer the asking of its own name")
        if rec is not None:
            p = mdns_from(f, "response")
            check(p is not None and p["flags"] == RESPONSE_FLAGS,
                  "the answer carries the flags the format gives, and nothing else",
                  f"the flags are {p['flags']:#06x}, not {RESPONSE_FLAGS:#06x}")
            check(p is not None and not p["questions"],
                  "the answer on the group does not carry the asking in it",
                  "the answer on the group repeated the asking")
            check(f.get("dst") == GROUP,
                  "the answer to one on the wire goes to the group",
                  f"it went to {f.get('dst')}")

        # The services: the screen is handed to the desktop, the password is set, the two
        # servers stand up, and the hang-up makes the service look again now.
        start = len(g.text())
        g.send("desktop present")
        g.wait("ready in", 60, start)
        set_vnc_password(g, VNC_PW)
        _cmd(g, "vncd start 5900", settle=0, per=300)
        _cmd(g, f"sshd start 22", settle=0, per=180)
        if pid is not None:
            _cmd(g, f"kill -HUP {pid}", settle=2)
        since = len(lan.seen())
        lan.udp4(GROUP, PORT, mquery(f"{HOST}._rfb._tcp.local", SRV))
        _, rfb = _replies(lan, since, f"{HOST}._rfb._tcp.local", SRV, seconds=60)
        check(rfb is not None, "the screen-sharing service answers on the group",
              "no answer for the screen-sharing service in the time allowed")
        if rfb is not None:
            prio, weight, port, tgt = rfb[4]
            check(port == 5900 and tgt == f"{HOST}.local",
                  "the answer of the screen points to the port the service took, on the name of the node",
                  f"port {port}, target {tgt}")
        since = len(lan.seen())
        lan.udp4(GROUP, PORT, mquery(f"{HOST}._ssh._tcp.local", SRV))
        _, shsvc = _replies(lan, since, f"{HOST}._ssh._tcp.local", SRV, seconds=60)
        check(shsvc is not None, "the shell service answers on the group",
              "no answer for the shell service in the time allowed")
        if shsvc is not None:
            check(shsvc[4][2] == 22, "the answer of the shell points to the port it took",
                  f"port {shsvc[4][2]}")
        # The text of a service is the empty text, the one zero byte, not a length of
        # what nothing is.
        since = len(lan.seen())
        lan.udp4(GROUP, PORT, mquery(f"{HOST}._ssh._tcp.local", TXT))
        _, txt = _replies(lan, since, f"{HOST}._ssh._tcp.local", TXT, seconds=30)
        check(txt is not None, "the text of the service is asked and answered",
              "no answer for the text of the service")
        if txt is not None:
            check(txt[4] == b"\x00",
                  "the text is the empty text, the one zero byte",
                  f"the text is {txt[4]!r}")

        # The shared screen goes off, and a goodbye comes for what it held.
        since = len(lan.seen())
        _cmd(g, "vncd stop", settle=2, per=60)
        if pid is not None:
            _cmd(g, f"kill -HUP {pid}", settle=2)
        _, rfb_off = _replies(lan, since, f"{HOST}._rfb._tcp.local", None, ttl_max=0, seconds=60)
        check(rfb_off is not None, "a goodbye comes when the shared screen goes off",
              "no goodbye for the screen in the time allowed")

        # A probe of the settled name, sent the way machines send it, is an asking, not a
        # fight: it is answered on the group, at once, for each of the three ways the two
        # proposals can stand.
        for value, what in (("192.0.2.254", "the later value"),
                            (GUEST, "the same value"),
                            ("192.0.2.1", "the earlier value")):
            since = len(lan.seen())
            lan.udp4(GROUP, PORT, probe_claim(f"{HOST}.local", value))
            f, rec = _replies(lan, since, f"{HOST}.local", A, ttl_min=1, seconds=15)
            check(rec is not None and f.get("dst") == GROUP,
                  f"a probe of the name with {what} is answered on the group, at once",
                  "the probe of the settled name was not answered to the group")
        since = len(lan.seen())
        lan.udp4(GROUP, PORT, mquery(f"{HOST}.local", A))
        _, rec = _replies(lan, since, f"{HOST}.local", A, ttl_min=1, seconds=30)
        check(rec is not None, "after the probes the node still holds the name it had",
              "the node was not holding its name after the probes of it")

        # The name is taken for good, by an answer that is not an asking, with the later
        # proposal: the node asks its name again, loses the standing, and takes the name
        # bramble-2.local, telling it the way it told the first (RFC 6762 9).
        since = len(lan.seen())
        lan.udp4(GROUP, PORT, claim(f"{HOST}.local", "192.0.2.254"))
        _, renamed = _replies(lan, since, f"{HOST}-2.local", A, ttl_min=1, unique=True, seconds=90)
        check(renamed is not None,
              "the name that is taken for good leads the node to bramble-2.local",
              "no telling of bramble-2.local in the time allowed")
        check(renamed is not None and renamed[4] == GUEST,
              "bramble-2.local is told with the address of the node",
              f"the value is {renamed[4] if renamed is not None else None}")

        # The new name is taken the same way, and the number goes on: the node takes
        # bramble-3.local.
        since = len(lan.seen())
        lan.udp4(GROUP, PORT, claim(f"{HOST}-2.local", "192.0.2.254"))
        _, renamed3 = _replies(lan, since, f"{HOST}-3.local", A, ttl_min=1, unique=True, seconds=90)
        check(renamed3 is not None,
              "the name bramble-2.local, taken the same way, leads the node to bramble-3.local",
              "no telling of bramble-3.local in the time allowed")

        # A taking that is not the later one is not a fight: the one with the same
        # proposal, and the one with the earlier, leave the name where it stands.
        for value in (GUEST, "192.0.2.1"):
            since = len(lan.seen())
            lan.udp4(GROUP, PORT, claim(f"{HOST}-3.local", value))
        time.sleep(12)
        since = len(lan.seen())
        lan.udp4(GROUP, PORT, mquery(f"{HOST}-3.local", A))
        _, rec = _replies(lan, since, f"{HOST}-3.local", A, ttl_min=1, seconds=30)
        check(rec is not None,
              "a taking that is not the later one leaves the name where it stands",
              "the node let go of bramble-3.local at a taking that is not the later one")

        # The asking of a type the name does not hold: the answer is the record that says
        # so, the next name the name itself, the type marked, not a silence (RFC 6762
        # 6.1).
        since = len(lan.seen())
        lan.udp4(GROUP, PORT, mquery(f"{HOST}-3.local", AAAA))
        end = time.time() + 30
        nsec = None
        while time.time() < end and nsec is None:
            for f in lan.seen()[since:]:
                if f.get("src") != GUEST or f.get("dst") != GROUP:
                    continue
                p = mdns_from(f, "response")
                if p is None:
                    continue
                for r in p["answers"]:
                    if r[1] == NSEC:
                        nsec = r
                        break
                if nsec is not None:
                    break
            if nsec is None:
                time.sleep(0.05)
        check(nsec is not None,
              "the address that is not there is answered with the record that says so",
              "no such record for the address that is not there in the time allowed")
        if nsec is not None:
            nxt, bm = nsec[4]
            check(nxt == f"{HOST}-3.local",
                  "the record that says so names the next name, which is the name itself",
                  f"the next name is {nxt}")
            # RFC 4034 4.1.2: block 0, one byte of bits, and type 1 (A) is the second bit.
            check(bytes(bm) == bytes.fromhex("000140"),
                  f"the record lists the one type there is, A ({bytes(bm).hex()})",
                  f"the list of types is {bytes(bm).hex()}, not 000140")

        # What the asker already holds with half or more of its life is not told again,
        # and the one it holds near its end is (RFC 6762 7).
        since = len(lan.seen())
        lan.udp4(GROUP, PORT, query_known(f"{HOST}-3.local", GUEST, ttl=3000))
        time.sleep(6)
        no_copy = not [f for f in lan.seen()[since:]
                       for r in records_named(mdns_from(f, "response"), f"{HOST}-3.local", A)
                       if r[3] > 0]
        check(no_copy, "what the asker already holds with its life is not told again",
              "the copy of the address was told again to one who holds it")
        since = len(lan.seen())
        lan.udp4(GROUP, PORT, query_known(f"{HOST}-3.local", GUEST, ttl=10))
        _, rec = _replies(lan, since, f"{HOST}-3.local", A, ttl_min=1, seconds=30)
        check(rec is not None, "what the asker holds near its end is told again",
              "the copy near its end was not told")

        # A plain question from a client of its own port, with the id of its ask: the
        # answer goes back to the client alone, the id and the asking repeated, no mark
        # of authority, the life of ten seconds at most (RFC 6762 6.7).
        since = len(lan.seen())
        lan.udp4(GROUP, PORT, lquery(f"{HOST}-3.local", A, ident=0x1234), sport=5354)
        end = time.time() + 30
        got = None
        while time.time() < end and got is None:
            for f in lan.seen()[since:]:
                if f.get("src") != GUEST or f.get("dst") != PEER:
                    continue
                if f.get("sport") != PORT or f.get("dport") != 5354:
                    continue
                p = mdns_from(f, "response", dport=5354)
                if p is None:
                    continue
                got = (f, p)
                break
            if got is None:
                time.sleep(0.05)
        check(got is not None,
              "the plain question from its own port is answered to the client alone",
              "no answer to the client alone in the time allowed")
        if got is not None:
            f, p = got
            check(p["id"] == 0x1234, "the answer repeats the id of the asking",
                  f"the id is {p['id']:#x}, not 0x1234")
            check(p["flags"] == QR, "the answer to the client alone carries no mark of authority",
                  f"the flags are {p['flags']:#06x}, not {QR:#06x}")
            check(any(n == f"{HOST}-3.local" and t == A for n, t, c in p["questions"]),
                  "the answer to the client alone repeats the asking",
                  "the asking was not in the answer")
            a = [r for r in p["answers"] if r[1] == A]
            check(any(r[3] <= 10 and r[2] == IN for r in a),
                  "the life of the answer to the client alone is ten seconds at most, and the flush mark is off",
                  f"the lives are {[r[3] for r in a]}, the classes {[r[2] for r in a]}")

        # The node, left to itself, is quiet: in sixty quiet seconds not a packet leaves
        # it, and the little it spends is the little it spends.
        c0 = _sched_cpu(g, pid) if pid is not None else 0
        since = len(lan.seen())
        time.sleep(60)
        n = sum(1 for f in lan.seen()[since:]
                if f.get("sport") == PORT and f.get("dport") == PORT
                and f.get("src") not in ("0.0.0.0", PEER) and f.get("type") == 0x0800)
        check(n == 0,
              "in sixty quiet seconds not a packet leaves the node",
              f"{n} packets in sixty quiet seconds")
        c1 = _sched_cpu(g, pid) if pid is not None else 0
        dms = c1 - c0
        # One look at the machine falls into every minute. It is an emulator that counts here,
        # beside others on one Mac: the check is for a service that spins or wakes all the time.
        check(0 < c0 and dms < 250,
              f"it runs for {dms:.1f} ms in the quiet minute",
              f"it ran for {dms:.1f} ms in the quiet minute (from {c0:.1f} ms)")

        # Anybody may put a link where the service writes its state; root must not write
        # through it.
        _cmd(g, "echo untouched > /root/linked; ln -sf /root/linked /tmp/com.bramble.mdnsd.status", settle=0)
        # The name the box goes by changes: the old one is told goodbye, and the new one
        # is asked before it is used. The write is asked again until
        # the box reads it back, because the line the serial carries may drop a letter, and a
        # name the box never read is a name it will not change.
        # The marker comes before the writing: the daemon watches the file, and the goodbye may be
        # out before the write is read back.
        since = len(lan.seen())
        for _ in range(6):
            _cmd(g, "echo wonder > /etc/hostname", settle=0)
            out = _cmd(g, 'echo "HN=$(cat /etc/hostname)"', settle=0, per=20)
            if "HN=wonder" in out:
                break
        if pid is not None:
            _cmd(g, f"kill -HUP {pid}", settle=2)
        _, bye3 = _replies(lan, since, f"{HOST}-3.local", None, ttl_max=0, seconds=60)
        check(bye3 is not None,
              "a change of the name is the goodbye of the old one",
              "no goodbye for the old name in the time allowed")

        def probe_new(f):
            if f.get("dst") != GROUP or f.get("src") != GUEST:
                return False
            p = mdns_from(f, "question")
            if p is None:
                return False
            return any(n == "wonder.local" for n, t, c in p["questions"]) and len(p["authority"]) > 0

        fp2 = lan.wait_for(probe_new, 60)
        check(fp2 is not None, "the new name is asked before it is used",
              "no asking of the new name in the time allowed")
        _, wrec = _replies(lan, since, "wonder.local", A, ttl_min=1, unique=True, seconds=60)
        check(wrec is not None and wrec[4] == GUEST,
              "the new name is held with the address of the node",
              "the new name was not held with the address of the node")

        # The state is written when the name has settled, a second or two after it is first told.
        for _ in range(10):
            out = _cmd(g, 'echo "LK=$(cat /root/linked) ST=$(grep -c wonder /tmp/com.bramble.mdnsd.status)"', settle=1)
            if "ST=1" in out:
                break
        check("LK=untouched ST=1" in out,
              "a link where the state is written is replaced, not written through", out[-200:])

        # The leaving of the name: the service stops, and it says goodbye to what it
        # holds, the life of zero, including the name it took (RFC 6762 8.3).
        since = len(lan.seen())
        _cmd(g, "launchctl stop com.bramble.mdnsd", settle=2, per=60)
        _, bye = _replies(lan, since, "wonder.local", A, ttl_max=0, seconds=30)
        check(bye is not None, "the leaving of the name is the goodbye of the record",
              "no goodbye for the name it held in the time allowed")
        gix = len(lan.seen())
        lan.udp4(GROUP, PORT, mquery("wonder.local", A))
        time.sleep(6)
        stray = [f for f in lan.seen()[gix:]
                 if f.get("src") == GUEST and f.get("dst") == GROUP
                 and records_named(mdns_from(f, "response"), "wonder.local")]
        check(not stray, "the name is not answered after it is left",
              f"{len(stray)} answers after the leaving")
    finally:
        g.close()
        lan.close()
    bad = [w for ok, w, _ in rows if not ok]
    print(f"\n{len(rows) - len(bad)}/{len(rows)} passed", flush=True)
    return 1 if bad else 0


if __name__ == "__main__":
    import sys as _sys
    _sys.exit(main())
