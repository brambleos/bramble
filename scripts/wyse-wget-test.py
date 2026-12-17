#!/usr/bin/env python3
"""What `wget` and `curl` leave behind on the Wyse when a download works, breaks off, is
stopped or may not write: the target is the whole new file or the old one, never a part,
and no `.part` stays.

usage: wyse-wget-test.py STICK
"""
import hashlib, http.server, importlib.util, os, re, shutil, sys, tempfile, threading, time

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("login", os.path.join(HERE, "wyse-login-test.py"))
login = importlib.util.module_from_spec(spec)
spec.loader.exec_module(login)
PROMPT = r"root@bramble:[^\n]*# "
BODY = bytes((i * 7 + (i >> 8)) & 0xFF for i in range(1_500_000))
SUM = hashlib.sha256(BODY).hexdigest()


class Server(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def do_GET(self):
        self.close_connection = True
        if self.path == "/silent":
            time.sleep(20)
            return
        self.send_response(200)
        if self.path == "/chunked":
            self.send_header("Transfer-Encoding", "chunked")
        else:
            self.send_header("Content-Length", str(len(BODY)))
        self.end_headers()
        try:
            if self.path == "/chunked":
                for at in range(0, len(BODY), 9973):
                    piece = BODY[at:at + 9973]
                    self.wfile.write(b"%x\r\n%s\r\n" % (len(piece), piece))
                self.wfile.write(b"0\r\n\r\n")
            elif self.path == "/lost":
                self.wfile.write(BODY[:400_000])
            elif self.path == "/slow":
                self.wfile.write(BODY[:400_000])
                self.wfile.flush()
                time.sleep(6)
                self.wfile.write(BODY[400_000:])
            else:
                self.wfile.write(BODY)
        except OSError:
            pass

    def log_message(self, *a):
        pass


def main():
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    httpd = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Server)
    threading.Thread(target=httpd.serve_forever, daemon=True).start()
    url = f"http://10.0.2.2:{httpd.server_address[1]}"
    work, bad, m = tempfile.mkdtemp(prefix="wyse-wget-"), 0, None

    def run(line, secs=40):
        at = len(m.text)
        m.type(line + "; echo status=$?")
        m.wait(r"\nstatus=\d+", secs)
        m.wait(PROMPT, 10)
        return "\n" + re.sub(r"root@bramble:[^\n]*?# ", "\n", m.text[at:])

    def row(ok, what, seen=""):
        nonlocal bad
        bad += login.check(ok, what)
        if not ok:
            print("      " + seen[-700:].replace("\n", "\n      "))

    def listing():
        return run("ls -la /tmp/w")

    try:
        stick = os.path.join(work, "stick.img")
        shutil.copyfile(sys.argv[1], stick)
        for name, size in (("emmc-test.img", 256 << 20), ("sata-test.img", 1 << 30)):
            with open(os.path.join(work, name), "wb") as f:
                f.truncate(size)
        m = login.Machine(stick, work, 0)
        m.wait(r"bramble login:", 180)
        m.type("root"); m.wait("Password:", 10)
        m.type("root"); m.wait(PROMPT, 20)
        m.pump(8)
        m.type("zsh -c \"printf 'longenough1\\\\nlongenough1\\\\n' | adduser ann\""); m.wait("adduser: added ann", 20); m.wait(PROMPT, 10)
        run("mkdir /tmp/w; chmod 755 /tmp/w")

        out = run(f"wget -q -O /tmp/w/new {url}/whole") + run("sha256sum /tmp/w/new")
        row("status=0" in out and SUM in out, "a new file arrives whole", out)
        out = run(f"curl -s -o /tmp/w/chunked {url}/chunked") + run("sha256sum /tmp/w/chunked")
        row("status=0" in out and SUM in out, "and so does one sent in chunks, with curl", out)

        run("echo old > /tmp/w/old; chmod 640 /tmp/w/old")
        out = run(f"wget -O /tmp/w/old {url}/lost") + run("cat /tmp/w/old")
        row("status=4" in out and "\nold\n" in out, "a connection lost half way leaves the old file", out)
        out = run(f"wget -O /tmp/w/never {url}/lost") + listing()
        row("status=4" in out and "never" not in out.split("status=4", 1)[1] and ".part" not in out, "and nothing at all where there was none", out)
        out = run(f"wget -q -O /tmp/w/old {url}/whole") + run("sha256sum /tmp/w/old") + listing()
        row(SUM in out and re.search(r"-rw-r-----.* old\n", out), "a replaced file keeps its mode", out)

        run("echo mine > /tmp/w/new.part")
        out = run(f"wget -q -O /tmp/w/new {url}/whole") + run("cat /tmp/w/new.part") + listing()
        row("mine" in out and ".part1" not in out, "somebody's own file called NAME.part stays", out)
        run("rm /tmp/w/new.part")

        out = run("echo secret > /tmp/w/priv; chmod 600 /tmp/w/priv; zsh -c '"
                  f"wget -q -O /tmp/w/priv {url}/slow & sleep 3; ls -l /tmp/w; wait'")
        row(re.search(r"-rw-------.* priv\.part\n", out), "a private file is private while its new copy arrives", out)

        out = run(f"wget -q -O /dev/null {url}/whole") + run("ls -l /dev/null")
        row("status=0" in out and re.search(r"\nc\S+ .*/dev/null", out), "/dev/null stays a device", out)
        out = run(f"wget -O /tmp/w {url}/whole") + run(f"curl -s -o /tmp/w {url}/whole")
        row("status=3" in out and "status=23" in out, "a folder as the target is refused, with each program's own status", out)

        run("mkdir /tmp/ann; echo keep > /tmp/ann/fixed; chmod 444 /tmp/ann/fixed; chown ann /tmp/ann")
        out = run(f"sudo -u ann wget -O /tmp/ann/fixed {url}/whole") + run("cat /tmp/ann/fixed")
        row("Permission denied" in out and "keep" in out, "a file the user may not write is not replaced by way of its folder", out)
        run("echo old > /tmp/all; chmod 666 /tmp/all")
        out = run(f"sudo -u ann wget -q -O /tmp/all {url}/whole") + run("sha256sum /tmp/all") + run("ls -la /tmp")
        row("status=0" in out and SUM in out and re.search(r"-rw-rw-rw-.* root .* all\n", out) and ".part" not in out,
            "one the user may write but not replace is written where it is", out)

        m.type(f"wget -O /tmp/w/silent {url}/silent")
        m.pump(3)
        os.write(m.proc.stdin.fileno(), b"\x03")
        began = time.monotonic()
        at = m.wait(PROMPT, 15) - began
        out = listing()
        row(at < 3 and "silent" not in out, "Ctrl-C ends a download that does not move (%.1f s)" % at, out)
        out = listing()
        row(".part" not in out, "no part of any download is left", out)
        m.off()
        print("%s: %d rows wrong" % ("FAIL" if bad else "PASS", bad))
        return 1 if bad else 0
    finally:
        if m and m.proc.poll() is None:
            m.proc.kill()
            m.proc.wait()
        httpd.shutdown()
        shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
