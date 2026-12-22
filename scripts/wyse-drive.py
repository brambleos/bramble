#!/usr/bin/env python3
"""One Dell boot, logged in to the desktop, driven by command files.

usage: python3 -I scripts/wyse-drive.py --out DIR --stick IMG [--serve DIR] [--script FILE]
                                        [--kernel IMG] [--cpio CPIO] [--mem 4G] [--smp N] [--idle N]

Boots a copy of the stick, logs root in on the serial console and on the desktop, adds a USB
mouse and then does what it is told, one command a line:

  key NAME [secs]        a key by its QEMU name (ctrl-s, meta_l-c, ret)
  type TEXT              types the text on the emulated keyboard
  click X Y [secs]       left click; also rclick, dclick, move X Y
  drag X0 Y0 X1 Y1 [N]   press, move (in N steps with a rest after each), let go
  wheel N [times]        turns the wheel, positive is up
  shot NAME              a picture of the screen in --out
  ask COMMAND            a command on the console, and its answer
  wait SECS REGEX        until the console prints it (from the last command on)
  pump SECS              lets time pass
  mark NAME              remembers the time; since NAME prints the seconds from it
  expect REGEX           the last answer must match, or the run fails
  same|differ A B [box]  compares two pictures by name, box as x0,y0,x1,y1
  quit

With --script the commands come from a file and the exit status says if all went well. Without
it the machine waits for files DIR/cmd/N.txt (N = 1, 2, ...) and answers each with DIR/cmd/N.out,
until `quit` or until --idle seconds pass with nothing to do.

--serve is offered to the machine at http://10.0.2.2:PORT/ ($URL in commands), and what it PUTs
there lands in --out/got.
"""
import argparse, http.server, importlib.util, json, math, os, re, select, socket, struct, subprocess, sys, tempfile, threading, time, zlib

HERE = os.path.dirname(os.path.abspath(__file__))
sys.dont_write_bytecode = True


def load(name, file):
    spec = importlib.util.spec_from_file_location(name, os.path.join(HERE, file))
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


s2 = load("s2", "wyse-stage2-test.py")
fatput = load("fatput", "fatput.py")

PROMPT = r"root@bramble:[^\n]*# "
ANCH = r"(?:%s)?" % PROMPT
MOUSE_BIND = r"(?m)^\s*usb\d+-\S+: 0627:0001 mouse[^\r\n]*"
KEYS = {" ": "spc", "-": "minus", ".": "dot", "\n": "ret", "\t": "tab", "/": "slash", ":": "shift-semicolon", "=": "equal",
        "_": "shift-minus", "?": "shift-slash", "&": "shift-7", "+": "shift-equal", "(": "shift-9", ")": "shift-0",
        "%": "shift-5", "*": "shift-8", ",": "comma", ";": "semicolon", "!": "shift-1", "'": "apostrophe",
        '"': "shift-apostrophe", "$": "shift-4", "#": "shift-3", "@": "shift-2"}


class Fail(Exception):
    pass


def png(w, h, px):
    def chunk(kind, data):
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data) & 0xFFFFFFFF)
    raw = b"".join(b"\0" + px[r * w * 3:(r + 1) * w * 3] for r in range(h))
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(raw, 3)) + chunk(b"IEND", b""))


class Drive:
    def __init__(self, a):
        self.a, self.text, self.frm, self.scale, self.cursor = a, "", 0, 1.0, (0, 0)
        self.shots, self.marks, self.answer, self.n = {}, {}, "", 0
        os.makedirs(os.path.join(a.out, "got"), exist_ok=True)
        os.makedirs(os.path.join(a.out, "cmd"), exist_ok=True)
        self.work = tempfile.mkdtemp(prefix="wyse-drive-")
        self.log = open(os.path.join(a.out, "serial.log"), "wb")
        self.serve()
        stick = os.path.join(self.work, "stick.img")
        subprocess.run(["cp", "-c", a.stick, stick], check=True)
        with open(os.path.join(self.work, "cmdline.txt"), "w") as f:
            f.write("console\n")
        for src, name in ((a.kernel, "bramble-wyse.img"), (a.cpio, "bramble-firmware.cpio"),
                          (os.path.join(self.work, "cmdline.txt"), "cmdline.txt")):
            if src:
                try:
                    fatput.remove(stick, 2048, name)
                except Exception:
                    pass
                subprocess.run([sys.executable, "-I", os.path.join(HERE, "fatput.py"), stick, "2048", src, name], check=True, stdout=subprocess.DEVNULL)
        with open(s2.OVMF_VARS, "rb") as i, open(os.path.join(self.work, "ovmf-vars-0.fd"), "wb") as o:
            o.write(i.read())
        for name, size in (("emmc-test.img", 64 << 20), ("sata-test.img", 128 << 20)):
            with open(os.path.join(self.work, name), "wb") as f:
                f.truncate(size)
        args, self.mon_path = s2.build_qemu_args(stick, False, self.work, a.smp, a.mem, boot_index=0)
        args += ["-qmp", "unix:%s,server,nowait" % os.path.join(self.work, "qmp.sock")]
        self.proc = subprocess.Popen(args, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        self.mon = None

    def serve(self):
        drive = self

        class Site(http.server.BaseHTTPRequestHandler):
            def do_GET(self):
                root = os.path.realpath(drive.a.serve or drive.a.out)
                path = os.path.realpath(os.path.join(root, self.path.split("?")[0].lstrip("/")))
                if not path.startswith(root + "/") or not os.path.isfile(path):
                    return self.send_error(404)
                size, start, end = os.path.getsize(path), 0, None
                m = re.match(r"bytes=(\d+)-(\d*)$", self.headers.get("Range", ""))
                if m:
                    start, end = int(m.group(1)), int(m.group(2)) if m.group(2) else None
                end = size - 1 if end is None else min(end, size - 1)
                self.send_response(206 if m else 200)
                if m:
                    self.send_header("Content-Range", "bytes %d-%d/%d" % (start, end, size))
                self.send_header("Content-Length", str(end - start + 1))
                self.end_headers()
                with open(path, "rb") as f:
                    f.seek(start)
                    left = end - start + 1
                    while left > 0:
                        b = f.read(min(1 << 20, left))
                        if not b:
                            break
                        self.wfile.write(b)
                        left -= len(b)

            def do_PUT(self):
                name = os.path.basename(self.path.rstrip("/")) or "upload"
                left = int(self.headers.get("Content-Length", "0"))
                with open(os.path.join(drive.a.out, "got", name), "wb") as f:
                    while left > 0:
                        b = self.rfile.read(min(1 << 20, left))
                        if not b:
                            break
                        f.write(b)
                        left -= len(b)
                self.send_response(201)
                self.send_header("Content-Length", "0")
                self.end_headers()

            do_POST = do_PUT

            def log_message(self, *args):
                pass

        self.httpd = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Site)
        self.url = "http://10.0.2.2:%d" % self.httpd.server_address[1]
        threading.Thread(target=self.httpd.serve_forever, daemon=True).start()

    def pump(self, secs):
        stop, fd = time.monotonic() + secs, self.proc.stdout.fileno()
        while True:
            left = stop - time.monotonic()
            if select.select([fd], [], [], max(0, min(left, 0.05)))[0]:
                got = os.read(fd, 65536)
                if not got:
                    raise Fail("QEMU ended:\n" + self.text[-800:])
                s = s2.strip_ansi(got.decode("utf-8", "replace")).replace("\r", "")
                self.text += s
                self.log.write(s.encode())
                self.log.flush()
            if left <= 0:
                return

    def wait(self, rx, frm, secs, must=True):
        stop = time.monotonic() + secs
        while True:
            m = re.search(rx, self.text[frm:])
            if m:
                return m
            if time.monotonic() > stop:
                if must:
                    raise Fail("never saw %r in %d s; last:\n%s" % (rx, secs, self.text[-600:]))
                return None
            self.pump(0.1)

    def give(self, line):
        fd, left, stop = self.proc.stdin.fileno(), (line + "\r").encode(), time.monotonic() + 40
        while left and time.monotonic() < stop:
            if select.select([], [fd], [], 0.2)[1]:
                left = left[max(os.write(fd, left[:256]), 1):]
                self.pump(0.02)

    def ask(self, cmd, secs=240):
        self.n += 1
        tag, frm = "drive%d" % self.n, len(self.text)
        self.give(cmd + "; echo %s-$?" % tag)
        m = self.wait(r"(?m)^(.*)%s-(\d+)$" % tag, frm, secs)
        out = self.text[frm:frm + m.start()] + m.group(1)
        first = out.find("\n")
        self.answer = out[first + 1:] if "echo " + tag in out[:first + 1] else out
        return self.answer, int(m.group(2))

    def send(self, cmd):
        s2.monitor_send(self.mon, cmd)

    def key(self, name, secs=0.1):
        self.send("sendkey " + name)
        self.pump(secs)

    def ppm(self):
        path = os.path.join(self.work, "shot.ppm")
        if os.path.exists(path):
            os.remove(path)
        self.send("screendump " + path)
        for _ in range(60):
            self.pump(0.1)
            if os.path.exists(path):
                with open(path, "rb") as f:
                    data = f.read()
                m = re.match(rb"P6\s+(\d+)\s+(\d+)\s+\d+\s", data)
                if m and len(data) - m.end() >= int(m.group(1)) * int(m.group(2)) * 3:
                    return int(m.group(1)), int(m.group(2)), data[m.end():]
        raise Fail("no picture of the screen")

    def home(self):
        for _ in range(12):
            self.send("mouse_move -900 -900")
            self.pump(0.04)
        self.cursor = (0, 0)
        self.pump(0.3)

    def walk(self, x, y):
        """The guest speeds the pointer up (src/cursor.rs `moved`); this solves for it, an axis at a time."""
        S = self.scale
        for axis, want in enumerate((x, y)):
            rem = want - self.cursor[axis]
            while abs(rem) > 1.0:
                dist = abs(rem)
                d = dist / (3.0 * S) if dist >= 3.0 * S * 24.44 else (-0.8 * S + math.sqrt(0.64 * S * S + 0.36 * S * dist)) / (0.18 * S)
                step = int(round(math.copysign(min(d, 40.0), rem)))
                if step == 0:
                    break
                self.send("mouse_move %d %d" % ((step, 0) if axis == 0 else (0, step)))
                self.pump(0.015)
                gain = min(abs(step) * (0.8 + 0.09 * abs(step)), 3.0 * abs(step)) * S
                rem -= math.copysign(max(gain, 1.0), step)
            p = list(self.cursor)
            p[axis] = want
            self.cursor = tuple(p)
        self.pump(0.1)

    def button(self, b, times=1):
        for _ in range(times):
            self.send("mouse_button %d" % b)
            self.pump(0.05)
            self.send("mouse_button 0")
            self.pump(0.07)

    def start(self):
        self.wait("bramble login: ", 0, 480)
        self.pump(3)
        frm = len(self.text)
        self.give("root")
        self.wait(r"(?i)password", frm, 60)
        self.pump(1.5)
        frm = len(self.text)
        self.give("root")
        self.wait(PROMPT, frm, 120)
        frm = len(self.text)
        self.give("desktop present")
        m = self.wait(ANCH + r"desktop: (\d+)x(\d+) at scale ([0-9.]+), ready in \d+ ms", frm, 240)
        self.scale = float(m.group(3))
        self.mon = s2.monitor_connect(self.mon_path)
        for _ in range(4):
            self.pump(5)
            s2.send_usb(self.mon, "root\n")
            if self.wait(ANCH + r"wayland: listening on", frm, 25, must=False):
                break
        else:
            raise Fail("the desktop login never took")
        self.pump(5)
        for _ in range(3):
            s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            s.settimeout(10)
            s.connect(os.path.join(self.work, "qmp.sock"))
            s.recv(65536)
            s.sendall(b'{"execute": "qmp_capabilities"}\n')
            s.recv(65536)
            frm = len(self.text)
            s.sendall(json.dumps({"execute": "device_add", "arguments": {"driver": "usb-mouse", "id": "usbmouse", "bus": "xhci.0"}}).encode() + b"\n")
            s.recv(65536)
            s.close()
            if self.wait(MOUSE_BIND, frm, 45, must=False):
                break
        else:
            raise Fail("the machine never bound the mouse")
        self.home()
        print("drive: ready, %s, scale %.2f, files at %s" % (m.group(0).strip(), self.scale, self.url), flush=True)

    def compare(self, a, b, box):
        (w, h, p), (w2, h2, q) = self.shots[a], self.shots[b]
        if (w, h) != (w2, h2):
            return -1
        x0, y0, x1, y1 = box or (0, 0, w, h)
        n = 0
        for y in range(max(0, y0), min(h, y1)):
            r = (y * w + x0) * 3, (y * w + min(w, x1)) * 3
            if p[r[0]:r[1]] != q[r[0]:r[1]]:
                n += sum(p[i:i + 3] != q[i:i + 3] for i in range(r[0], r[1], 3))
        return n

    def run(self, line):
        line = line.replace("$URL", self.url)
        verb, _, rest = line.partition(" ")
        w = rest.split()
        num = [float(v) for v in w if re.fullmatch(r"-?[0-9.]+", v)]
        if verb == "key":
            self.key(w[0], float(w[1]) if len(w) > 1 else 0.3)
        elif verb == "type":
            for ch in rest.replace("\\n", "\n").replace("\\t", "\t"):
                self.key(KEYS.get(ch, "shift-" + ch.lower() if ch.isupper() else ch), 0.04)
            self.pump(0.3)
        elif verb in ("click", "rclick", "dclick", "move"):
            self.walk(int(num[0]), int(num[1]))
            if verb != "move":
                self.button(4 if verb == "rclick" else 1, 2 if verb == "dclick" else 1)
            self.pump(num[2] if len(num) > 2 else 0.5)
        elif verb == "drag":
            self.walk(int(num[0]), int(num[1]))
            self.send("mouse_button 1")
            self.pump(0.15)
            parts = int(num[4]) if len(num) > 4 else 1
            for i in range(1, parts + 1):
                self.walk(*(int(num[k] + (num[k + 2] - num[k]) * i / parts) for k in (0, 1)))
            self.pump(0.15)
            self.send("mouse_button 0")
            self.pump(0.4)
        elif verb == "wheel":
            for _ in range(int(num[1]) if len(num) > 1 else 1):
                self.send("mouse_move 0 0 %d" % -int(num[0]))
                self.pump(0.05)
        elif verb == "home":
            self.home()
        elif verb == "shot":
            img = self.ppm()
            self.shots[w[0]] = img
            path = os.path.join(self.a.out, w[0] + ".png")
            with open(path, "wb") as f:
                f.write(png(*img))
            return "%s %dx%d" % (path, img[0], img[1])
        elif verb == "ask":
            out, code = self.ask(rest)
            return out.rstrip() + ("" if code == 0 else "\n[exit %d]" % code)
        elif verb == "wait":
            m = self.wait(rest.split(" ", 1)[1], self.frm, float(w[0]))
            return m.group(0).strip()
        elif verb == "pump":
            self.pump(float(w[0]))
        elif verb == "mark":
            self.marks[w[0]] = time.monotonic()
            self.frm = len(self.text)
        elif verb == "since":
            return "%s: %.2f s" % (w[0], time.monotonic() - self.marks[w[0]])
        elif verb == "expect":
            if not re.search(rest, self.answer):
                raise Fail("expected %r in:\n%s" % (rest, self.answer[-800:]))
            return "ok   " + rest
        elif verb in ("same", "differ"):
            n = self.compare(w[0], w[1], [int(v) for v in w[2].split(",")] if len(w) > 2 else None)
            if (n == 0) != (verb == "same"):
                raise Fail("%s: %d pixels differ" % (line, n))
            return "ok   %s: %d pixels differ" % (line, n)
        elif verb == "quit":
            raise EOFError
        elif verb and not verb.startswith("#"):
            raise Fail("no such command: " + verb)
        return ""

    def lines(self, lines, out):
        for line in lines:
            line = line.rstrip("\n")
            if not line.strip():
                continue
            print("> " + line, file=out, flush=True)
            got = self.run(line)
            if got:
                print(got, file=out, flush=True)

    def stop(self):
        try:
            s2.stop_qemu(self.proc, clean=False)
        finally:
            self.httpd.shutdown()
            subprocess.run(["rm", "-rf", self.work])


def main():
    root = os.path.dirname(HERE)
    p = argparse.ArgumentParser()
    p.add_argument("--out", required=True)
    p.add_argument("--stick", default=os.path.join(root, "build/wyse/stick.img"))
    p.add_argument("--kernel")
    p.add_argument("--cpio")
    p.add_argument("--serve")
    p.add_argument("--script")
    p.add_argument("--smp", type=int, default=4)
    p.add_argument("--mem", default="4G")
    p.add_argument("--idle", type=int, default=900)
    a = p.parse_args()
    os.makedirs(a.out, exist_ok=True)
    d, bad = Drive(a), 0
    try:
        d.start()
        if a.script:
            with open(a.script) as f:
                d.lines(f, sys.stdout)
            print("drive: all commands went well", flush=True)
            return 0
        n, last = 1, time.monotonic()
        while time.monotonic() - last < a.idle:
            path = os.path.join(a.out, "cmd", "%d.txt" % n)
            if not os.path.exists(path):
                d.pump(0.2)
                continue
            with open(path) as f, open(os.path.join(a.out, "cmd", "%d.part" % n), "w") as out:
                try:
                    d.lines(f, out)
                except Fail as e:
                    print("FAIL " + str(e), file=out)
                except EOFError:
                    os.rename(out.name, out.name[:-4] + "out")
                    break
                except Exception as e:
                    print("ERROR %s: %s" % (type(e).__name__, e), file=out)
            os.rename(os.path.join(a.out, "cmd", "%d.part" % n), os.path.join(a.out, "cmd", "%d.out" % n))
            n, last = n + 1, time.monotonic()
    except (Fail, EOFError) as e:
        if isinstance(e, Fail):
            print("FAIL " + str(e), flush=True)
            bad = 1
    finally:
        d.stop()
    return bad


if __name__ == "__main__":
    sys.exit(main())
