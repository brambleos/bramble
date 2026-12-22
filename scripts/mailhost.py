#!/usr/bin/env python3
"""A mail provider small enough for one test: IMAP, SMTP and the autoconfig page Thunderbird asks a
domain for. Everything in it is invented, and it answers this Mac's own loopback address only,
which is where an emulated guest's connections to 10.0.2.2 come from.

    host = MailHost("ada@bramble.test", "secret", [message bytes, ...], folder)
    host.asked   every command it was given, without passwords
    host.sent    the messages SMTP took
    host.boxes   the folders: name -> list of [uid, flags, bytes]
    host.stop()

IMAP and SMTP speak TLS from the first byte, as a real provider's do, with a certificate for
mail.DOMAIN signed by an authority made in `folder` for this run; the web page serves the
authority's certificate as /ca.pem.
"""
import base64
import http.server
import os
import re
import socketserver
import ssl
import subprocess
import threading


class Local(socketserver.ThreadingTCPServer):
    allow_reuse_address = True
    daemon_threads = True
    tls = None

    def finish_request(self, request, address):
        try:
            with self.tls.wrap_socket(request, server_side=True) as s:
                self.RequestHandlerClass(s, address, self)
        except (ssl.SSLError, ConnectionError):
            pass  # the other side left, or did not trust the certificate

    def verify_request(self, request, address):
        return address[0] == "127.0.0.1"


class Web(http.server.ThreadingHTTPServer):
    verify_request = Local.verify_request


class MailHost:
    def __init__(self, address, password, messages, folder, web_port=80):
        self.address, self.password = address, password
        self.asked, self.sent, self.next = [], [], 1
        self.lock = threading.Lock()
        self.boxes = {n: [] for n in ("INBOX", "Sent", "Drafts", "Trash")}
        for m in messages:
            self.add("INBOX", m, set())
        host = self
        self.certificate(folder)
        self.imap = Local(("127.0.0.1", 0), type("Imap", (Imap,), {"host": host}))
        self.smtp = Local(("127.0.0.1", 0), type("Smtp", (Smtp,), {"host": host}))
        # Below 1024 this Mac lets a user bind the wildcard address only; verify_request keeps
        # every other machine out.
        self.web = Web(("0.0.0.0", web_port), type("Page", (Page,), {"host": host}))
        self.servers = [self.imap, self.smtp, self.web]
        for s in self.servers:
            threading.Thread(target=s.serve_forever, daemon=True).start()

    def certificate(self, folder):
        """An authority and a server certificate, for two days."""
        def openssl(*args):
            subprocess.run(["openssl", *args], cwd=folder, check=True, capture_output=True)
        name = "mail." + self.address.split("@")[1]
        with open(os.path.join(folder, "ext"), "w") as f:
            f.write(f"subjectAltName=DNS:{name}\nbasicConstraints=CA:FALSE\nextendedKeyUsage=serverAuth\n")
        openssl("req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "2", "-keyout", "ca.key", "-out", "ca.pem", "-subj", "/CN=Bramble test authority")
        openssl("req", "-new", "-newkey", "rsa:2048", "-nodes", "-keyout", "mail.key", "-out", "mail.csr", "-subj", f"/CN={name}")
        openssl("x509", "-req", "-in", "mail.csr", "-CA", "ca.pem", "-CAkey", "ca.key", "-CAcreateserial", "-days", "2", "-extfile", "ext", "-out", "mail.pem")
        with open(os.path.join(folder, "ca.pem"), "rb") as f:
            self.authority = f.read()
        Local.tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        Local.tls.load_cert_chain(os.path.join(folder, "mail.pem"), os.path.join(folder, "mail.key"))

    def add(self, box, data, flags):
        with self.lock:
            self.boxes.setdefault(box, []).append([self.next, flags, data.replace(b"\r\n", b"\n").replace(b"\n", b"\r\n")])
            self.next += 1

    def stop(self):
        for s in self.servers:
            s.shutdown()
            s.server_close()

    def config(self):
        domain = self.address.split("@")[1]

        def server(tag, kind, port):
            return (f'<{tag} type="{kind}"><hostname>mail.{domain}</hostname><port>{port}</port><socketType>SSL</socketType>'
                    f"<authentication>password-cleartext</authentication><username>%EMAILADDRESS%</username></{tag}>")
        return (f'<?xml version="1.0"?><clientConfig version="1.1"><emailProvider id="{domain}"><domain>{domain}</domain>'
                f"<displayName>Bramble test mail</displayName><displayShortName>Bramble</displayShortName>"
                + server("incomingServer", "imap", self.imap.server_address[1]) + server("outgoingServer", "smtp", self.smtp.server_address[1])
                + "</emailProvider></clientConfig>").encode()


class Page(http.server.BaseHTTPRequestHandler):
    host = None

    def do_GET(self):
        self.host.asked.append("web " + self.path.split("?")[0])
        path = self.path.split("?")[0]
        body = self.host.config() if path.endswith("/config-v1.1.xml") else self.host.authority if path == "/ca.pem" else b"<h1>Bramble test page</h1>" if path == "/page" else None
        found, body = body is not None, body or b"no such page"
        self.send_response(200 if found else 404)
        self.send_header("Content-Type", "text/xml" if path.endswith(".xml") else "text/html" if path == "/page" else "text/plain")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *args):
        pass


class Lines(socketserver.StreamRequestHandler):
    host = None

    def say(self, line):
        self.wfile.write(line.encode() + b"\r\n")

    def line(self):
        got = self.rfile.readline()
        return got.decode("utf-8", "replace").rstrip("\r\n") if got else None

    def plain(self, text):
        parts = base64.b64decode(text).decode().split("\0")
        return parts[-2:] == [self.host.address, self.host.password]


class Smtp(Lines):
    def handle(self):
        self.say("220 mail test")
        while (line := self.line()) is not None:
            verb = line.split(" ")[0].upper()
            self.host.asked.append("smtp " + (verb if verb == "AUTH" else line))
            if verb == "EHLO":
                self.wfile.write(b"250-mail test\r\n250-AUTH PLAIN\r\n250 8BITMIME\r\n")
            elif verb == "AUTH":
                given = line.split(" ")[2] if line.count(" ") > 1 else (self.say("334 "), self.line())[1]
                self.say("235 ok" if self.plain(given) else "535 wrong name or password")
            elif verb == "DATA":
                self.say("354 go on")
                data = b""
                while (part := self.rfile.readline()) not in (b".\r\n", b""):
                    data += part[1:] if part.startswith(b"..") else part
                self.host.sent.append(data)
                self.say("250 taken")
            elif verb == "QUIT":
                self.say("221 bye")
                return
            else:
                self.say("250 ok")


class Imap(Lines):
    def handle(self):
        self.box, self.known = None, 0
        self.say("* OK mail test")
        while (line := self.line()) is not None:
            # A literal is announced as {n} at the end of a line and follows it.
            data = b""
            while m := re.search(r"\{(\d+)(\+?)\}$", line):
                if not m[2]:
                    self.say("+ go on")
                data = self.rfile.read(int(m[1]))
                line = line[:m.start()] + ('"' + data.decode() + '"' if len(data) < 200 else "") + (self.line() or "")
            tag, _, rest = line.partition(" ")
            verb, _, rest = rest.partition(" ")
            verb = verb.upper()
            uid = verb == "UID"
            if uid:
                verb, _, rest = rest.partition(" ")
                verb = verb.upper()
            self.host.asked.append("imap " + verb + ("" if verb in ("LOGIN", "AUTHENTICATE") else " " + rest[:120]))
            call = getattr(self, "do_" + verb.lower(), None)
            if call is None:
                self.say(f"{tag} BAD {verb} is not in this server")
                continue
            answer = call(rest, uid, data)
            self.news()
            self.say(f"{tag} {answer or 'OK done'}")
            if verb == "LOGOUT":
                return

    def rows(self, spec, uid):
        rows = self.host.boxes[self.box]
        out = []
        for part in spec.split(","):
            a, _, b = part.partition(":")
            last = (rows[-1][0] if rows else 0) if uid else len(rows)
            lo, hi = (last if v == "*" else int(v) for v in (a, b or a))
            lo, hi = min(lo, hi), max(lo, hi)
            out += [(i + 1, r) for i, r in enumerate(rows) if lo <= (r[0] if uid else i + 1) <= hi]
        return out

    def news(self):
        if self.box is not None and len(self.host.boxes[self.box]) != self.known:
            self.known = len(self.host.boxes[self.box])
            self.say(f"* {self.known} EXISTS")

    def name(self, text):
        text = text.strip().strip('"')
        return "INBOX" if text.upper() == "INBOX" else text

    def do_capability(self, *_):
        self.say("* CAPABILITY IMAP4rev1 IDLE AUTH=PLAIN UIDPLUS NAMESPACE SPECIAL-USE")

    def do_noop(self, *_):
        pass

    do_check = do_subscribe = do_unsubscribe = do_noop

    def do_logout(self, *_):
        self.say("* BYE")

    def do_login(self, rest, *_):
        return "OK in" if re.findall(r'"([^"]*)"|(\S+)', rest) and [a or b for a, b in re.findall(r'"([^"]*)"|(\S+)', rest)] == [self.host.address, self.host.password] else "NO wrong name or password"

    def do_authenticate(self, rest, *_):
        given = rest.split(" ")[1] if " " in rest else (self.say("+ "), self.line())[1]
        return "OK in" if self.plain(given) else "NO wrong name or password"

    def do_namespace(self, *_):
        self.say('* NAMESPACE (("" "/")) NIL NIL')

    def do_list(self, rest, *_):
        if rest.endswith('""'):
            self.say('* LIST (\\Noselect) "/" ""')
            return
        want = self.name(rest.split(" ")[-1] if not rest.endswith(")") else "*")
        for n in self.host.boxes:
            if want in ("*", "%", n):
                use = "" if n == "INBOX" else " \\" + n
                self.say(f'* LIST (\\HasNoChildren{use}) "/" "{n}"')

    def do_lsub(self, rest, *_):
        for n in self.host.boxes:
            self.say(f'* LSUB () "/" "{n}"')

    def do_create(self, rest, *_):
        self.host.boxes.setdefault(self.name(rest), [])

    def do_select(self, rest, *_):
        self.box = self.name(rest)
        rows = self.host.boxes.get(self.box)
        if rows is None:
            self.box = None
            return "NO no such folder"
        self.known = len(rows)
        self.say(f"* {len(rows)} EXISTS")
        self.say("* 0 RECENT")
        self.say("* FLAGS (\\Seen \\Answered \\Flagged \\Deleted \\Draft)")
        self.say("* OK [PERMANENTFLAGS (\\Seen \\Answered \\Flagged \\Deleted \\Draft \\*)] kept")
        self.say("* OK [UIDVALIDITY 1] ids")
        self.say(f"* OK [UIDNEXT {self.host.next}] next")
        return "OK [READ-WRITE] open"

    do_examine = do_select

    def do_status(self, rest, *_):
        n = self.name(rest.partition("(")[0])
        rows = self.host.boxes.get(n, [])
        unseen = sum(1 for r in rows if "\\Seen" not in r[1])
        self.say(f'* STATUS "{n}" (MESSAGES {len(rows)} UNSEEN {unseen} UIDNEXT {self.host.next} UIDVALIDITY 1 RECENT 0)')

    def do_search(self, rest, uid, _):
        rows = self.host.boxes[self.box]
        self.say("* SEARCH" + "".join(f" {r[0] if uid else i + 1}" for i, r in enumerate(rows) if "\\Deleted" not in r[1]))

    def do_fetch(self, rest, uid, _):
        spec, _, items = rest.partition(" ")
        for n, row in self.rows(spec, uid):
            out = [b"UID %d" % row[0]]
            if "FLAGS" in items:
                out.append(b"FLAGS (" + " ".join(sorted(row[1])).encode() + b")")
            if "RFC822.SIZE" in items:
                out.append(b"RFC822.SIZE %d" % len(row[2]))
            if "INTERNALDATE" in items:
                out.append(b'INTERNALDATE "21-Dec-2026 09:00:00 +0000"')
            head, _, body = row[2].partition(b"\r\n\r\n")
            for whole, peek, what, part in re.findall(r"(BODY(\.PEEK)?\[([^\]]*)\](<\d+\.\d+>)?)", items):
                if what.startswith("HEADER.FIELDS"):
                    names = {w.upper() for w in what[what.index("(") + 1:what.index(")")].split()}
                    fields = re.findall(rb"(?ms)^[^ \t:]+:.*?(?=^[^ \t]|\Z)", head + b"\r\n")
                    data = b"".join(f for f in fields if f.split(b":")[0].decode().upper() in names) + b"\r\n"
                elif what == "HEADER":
                    data = head + b"\r\n\r\n"
                elif what == "TEXT":
                    data = body
                else:
                    data = row[2]
                label = f"BODY[{what}]"
                if part:
                    at, count = map(int, part[1:-1].split("."))
                    data = data[at:at + count]
                    label += f"<{at}>"
                if not peek:
                    row[1].add("\\Seen")
                out.append(label.encode() + b" {%d}\r\n" % len(data) + data)
            self.wfile.write(b"* %d FETCH (" % n + b" ".join(out) + b")\r\n")

    def do_store(self, rest, uid, _):
        spec, how, flags = rest.split(" ", 2)
        given = set(flags.strip("()").split())
        for n, row in self.rows(spec, uid):
            row[1] = row[1] | given if how[0] == "+" else row[1] - given if how[0] == "-" else given
            self.say(f"* {n} FETCH (UID {row[0]} FLAGS ({' '.join(sorted(row[1]))}))")

    def do_copy(self, rest, uid, _):
        spec, _, to = rest.partition(" ")
        if self.name(to) not in self.host.boxes:
            return "NO [TRYCREATE] no such folder"
        for _, row in self.rows(spec, uid):
            self.host.add(self.name(to), row[2], set(row[1]))

    def do_expunge(self, *_):
        rows = self.host.boxes[self.box]
        for i in range(len(rows) - 1, -1, -1):
            if "\\Deleted" in rows[i][1]:
                del rows[i]
                self.say(f"* {i + 1} EXPUNGE")
        self.known = len(rows)

    def do_close(self, *_):
        self.box = None

    def do_append(self, rest, uid, data):
        self.host.add(self.name(re.match(r'"[^"]*"|\S+', rest)[0]), data, {"\\Seen"})

    def do_idle(self, *_):
        self.say("+ waiting")
        self.connection.settimeout(1.0)
        got = b""
        try:
            while not got.upper().startswith(b"DONE"):
                try:
                    got = self.connection.recv(64)
                    if not got:
                        return
                except TimeoutError:
                    self.news()
        finally:
            self.connection.settimeout(None)
