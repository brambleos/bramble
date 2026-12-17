#!/usr/bin/env python3
"""Build and serve a signed Bramble system repository for the wyse board.

usage: python3 -I scripts/wyse-repo.py build --out DIR --version V
       [--serial N] --kernel F --cpio F [--key FILE]
       python3 -I scripts/wyse-repo.py serve --out DIR --key FILE --port P
       [--chunk-bytes N] [--chunk-delay-ms M]

`build` writes DIR/system/wyse/{index,index.sig,VERSION/bramble-wyse.img,
VERSION/bramble-firmware.cpio}, signed with the key in FILE (created if
absent; default DIR.key), and exits. `serve` serves an already built
repository until killed. The payload files are sent in --chunk-bytes pieces
with --chunk-delay-ms between pieces, so the guest's download is slow enough
for a power cut to land inside the staging.
"""
import argparse
import hashlib
import http.server
import importlib.util
import os
import sys
import threading
import time

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("pkgrepo", os.path.join(HERE, "pkgrepo.py"))
ed = importlib.util.module_from_spec(spec)
spec.loader.exec_module(ed)


def cpio_entry(name, data, mode=0o100444):
    n = name.encode() + b"\0"
    fields = [0, mode, 0, 0, 1, 0, len(data), 0, 0, 0, 0, len(n), 0]
    head = b"070701" + b"".join(b"%08X" % f for f in fields) + n
    head += b"\0" * (-len(head) % 4)
    return head + data + b"\0" * (-len(data) % 4)


def mark_cpio(src, dst, board, version):
    """Add the bramble-release marker the update engine needs to know which
    version it is running; the loader passes the cpio through unchanged."""
    data = open(src, "rb").read()
    if not data.startswith(b"070701"):
        raise SystemExit(f"wyse-repo: {src} is not a newc CPIO archive")
    if b"bramble-release\0" in data[:4096]:
        print(f"MARKED {dst} (already marked)", flush=True)
        return
    marker = f"bramble-release 1\nboard {board}\nversion {version}\n".encode()
    out = cpio_entry("bramble-release", marker) + data
    tmp = dst + ".part"
    with open(tmp, "wb") as f:
        f.write(out)
        f.flush()
        os.fsync(f.fileno())
    os.replace(tmp, dst)
    print(f"MARKED {dst} (board {board}, version {version})", flush=True)


def build(out, version, kernel, cpio, serial, secret):
    pub = ed.public_key(secret)
    root = os.path.join(out, "system", "wyse")
    rel = os.path.join(root, version)
    os.makedirs(rel, exist_ok=True)
    files = {}
    for role, src in (("kernel", kernel), ("cpio", cpio)):
        data = open(src, "rb").read()
        dest = os.path.join(rel, "bramble-" + ("wyse.img" if role == "kernel" else "firmware.cpio"))
        open(dest, "wb").write(data)
        files[role] = (len(data), hashlib.sha512(data).hexdigest(), os.path.relpath(dest, out))
    index = (
        "bramble-system 1\n"
        "board wyse\n"
        f"serial {serial}\n"
        f"version {version}\n"
        "notes wyse update test repository\n"
        + "".join(f"file {r} {n} {d} {p}\n" for r, (n, d, p) in files.items())
    )
    open(os.path.join(root, "index"), "w").write(index)
    open(os.path.join(root, "index.sig"), "w").write(ed.sign(secret, index.encode()).hex() + "\n")
    return pub.hex()


def keyfile(path):
    """The repository key: read it if the file is there, otherwise create it."""
    if os.path.exists(path):
        return ed.read_key(path)
    secret = os.urandom(32)
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    with os.fdopen(fd, "w") as fh:
        fh.write(secret.hex() + "\n")
    return secret


class Throttled(http.server.SimpleHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def __init__(self, *a, out, chunk_bytes, chunk_delay, **kw):
        # The attributes before the super call: BaseRequestHandler runs the
        # whole request from inside it, so send_head would read them set.
        self.out = out
        self.chunk_bytes = chunk_bytes
        self.chunk_delay = chunk_delay
        super().__init__(*a, directory=out, **kw)

    def log_message(self, *a):
        pass

    def send_head(self):
        base = os.path.basename(self.path.split("?", 1)[0])
        if base in ("bramble-wyse.img", "bramble-firmware.cpio"):
            path = self.translate_path(self.path)
            if not os.path.isfile(path):
                self.send_error(404)
                return None
            data = open(path, "rb").read()
            self.send_response(200)
            self.send_header("Content-type", "application/octet-stream")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            for i in range(0, len(data), self.chunk_bytes):
                self.wfile.write(data[i : i + self.chunk_bytes])
                self.wfile.flush()
                time.sleep(self.chunk_delay)
            return None
        return super().send_head()


def main():
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest="cmd", required=True)
    b = sub.add_parser("build", help="build the repository and exit")
    b.add_argument("--out", required=True)
    b.add_argument("--version", required=True)
    b.add_argument("--serial", type=int, default=1)
    b.add_argument("--kernel", required=True)
    b.add_argument("--cpio", required=True)
    b.add_argument("--key", default=None,
                   help="the key file, created if absent; default OUT.key")
    m = sub.add_parser("mark", help="add the bramble-release marker to a firmware cpio")
    m.add_argument("--cpio", required=True)
    m.add_argument("--out", required=True)
    m.add_argument("--board", default="wyse")
    m.add_argument("--version", required=True)
    s = sub.add_parser("serve", help="serve an already built repository")
    s.add_argument("--out", required=True)
    s.add_argument("--key", required=True)
    s.add_argument("--port", type=int, required=True)
    s.add_argument("--chunk-bytes", type=int, default=512 << 10)
    s.add_argument("--chunk-delay-ms", type=int, default=100)
    args = ap.parse_args()

    if args.cmd == "build":
        key = args.key or (args.out + ".key")
        secret = keyfile(key)
        pub = build(args.out, args.version, args.kernel, args.cpio, args.serial, secret)
        print(f"PUB {pub}", flush=True)
        return
    if args.cmd == "mark":
        mark_cpio(args.cpio, args.out, args.board, args.version)
        return
    secret = ed.read_key(args.key)
    pub = ed.public_key(secret).hex()
    httpd = http.server.ThreadingHTTPServer(("127.0.0.1", args.port), lambda *a, **kw: Throttled(*a, out=args.out, chunk_bytes=args.chunk_bytes, chunk_delay=args.chunk_delay_ms / 1000.0, **kw))
    port = httpd.server_address[1]
    print(f"URL http://127.0.0.1:{port}/  PUB {pub}", flush=True)
    print(f"PORT {port}", flush=True)
    httpd.serve_forever()


if __name__ == "__main__":
    main()
