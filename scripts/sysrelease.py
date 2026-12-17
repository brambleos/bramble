#!/usr/bin/env python3
import hashlib
import importlib.util
import os
import re
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
FORMAT = "bramble-system 1"
MARKER = "bramble-release"
MARKER_FORMAT = "bramble-release 1"
BOARDS = ("pi3", "pi4", "pi5", "wyse")
VERSION = re.compile(r"^[0-9]{1,9}(\.[0-9]{1,9}){0,3}$")
KERNEL_MAX = 64 << 20
INITRAMFS_MAX = 256 << 20
NOTES_MAX = 200
USAGE = """usage: sysrelease.py build OUT KEYFILE VERSION SERIAL BOARD=KERNEL,CPIO... [--notes TEXT]
       sysrelease.py marker BOARD VERSION
build writes OUT/system/BOARD/index, index.sig and VERSION/ with the kernel and the initramfs,
signed with the repository key pkgrepo.py makes. SERIAL 0 picks the time. Nothing is published."""


def load(name, file):
    spec = importlib.util.spec_from_file_location(name, os.path.join(HERE, file))
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


repo = load("pkgrepo", "pkgrepo.py")


def entry(name, data, mode):
    name = name.encode() + b"\0"
    fields = [0, mode, 0, 0, 1, 0, len(data), 0, 0, 0, 0, len(name), 0]
    head = b"070701" + b"".join(b"%08X" % f for f in fields) + name
    head += b"\0" * (-len(head) % 4)
    return head + data + b"\0" * (-len(data) % 4)


def marker(board, version):
    return f"{MARKER_FORMAT}\nboard {board}\nversion {version}\n".encode()


def initramfs(base, board, version):
    if not base.startswith(b"070701"):
        sys.exit("sysrelease: the initramfs is not a newc CPIO archive")
    return entry(MARKER, marker(board, version), 0o100444) + base


def put(path, data):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    if os.path.exists(path):
        if open(path, "rb").read() != data:
            sys.exit(f"sysrelease: {path} is already published with different contents; raise the version")
        return
    tmp = path + ".part"
    with open(tmp, "wb") as f:
        f.write(data)
        f.flush()
        os.fsync(f.fileno())
    os.replace(tmp, path)


def old_serial(index):
    if not os.path.exists(index):
        return 0
    m = re.search(r"^serial (\d+)$", open(index).read(), re.M)
    return int(m[1]) if m else 0


def release(out, secret, version, serial, board, kernel, cpio, notes):
    k = open(kernel, "rb").read()
    c = initramfs(open(cpio, "rb").read(), board, version)
    if not 64 <= len(k) <= KERNEL_MAX:
        sys.exit(f"sysrelease: {kernel} has a bad size ({len(k)} bytes)")
    if not 64 <= len(c) <= INITRAMFS_MAX:
        sys.exit(f"sysrelease: {cpio} has a bad size ({len(c)} bytes)")
    here = os.path.join(out, "system", board)
    index = os.path.join(here, "index")
    last = old_serial(index)
    if serial == 0:
        serial = max(int(time.time()), last + 1)
    elif serial <= last:
        sys.exit(f"sysrelease: {board}: serial {serial} is not above the published {last}")
    lines = [FORMAT, f"board {board}", f"serial {serial}", f"version {version}"]
    if notes:
        lines.append(f"notes {notes}")
    # The wyse firmware archive boots beside the kernel from its own fixed
    # name; the pi boards keep the board-named initramfs.
    archive = ("cpio", "bramble-firmware.cpio") if board == "wyse" else ("initramfs", f"bramble-{board}.cpio")
    for role, data, name in (("kernel", k, f"bramble-{board}.img"), (archive[0], c, archive[1])):
        rel = f"system/{board}/{version}/{name}"
        put(os.path.join(out, rel), data)
        lines.append(f"file {role} {len(data)} {hashlib.sha512(data).hexdigest()} {rel}")
    text = ("\n".join(lines) + "\n").encode()
    sig = (repo.sign(secret, text).hex() + "\n").encode()
    for name, data in (("index.part", text), ("index.sig.part", sig)):
        with open(os.path.join(here, name), "wb") as f:
            f.write(data)
            f.flush()
            os.fsync(f.fileno())
    os.replace(os.path.join(here, "index.sig.part"), os.path.join(here, "index.sig"))
    os.replace(os.path.join(here, "index.part"), index)
    print(f"sysrelease: {board} {version} serial {serial}: kernel {len(k)} bytes, firmware {len(c)} bytes")
    return serial


def main():
    args = sys.argv[1:]
    notes = ""
    if "--notes" in args:
        i = args.index("--notes")
        if i + 1 >= len(args):
            sys.exit("sysrelease: --notes needs a line of text")
        notes = args[i + 1]
        del args[i:i + 2]
    if args[:1] == ["marker"] and len(args) == 3:
        sys.stdout.write(marker(args[1], args[2]).decode())
        return
    if args[:1] != ["build"] or len(args) < 6:
        sys.exit(USAGE)
    out, key, version, serial = args[1], args[2], args[3], args[4]
    if not VERSION.match(version):
        sys.exit(f"sysrelease: bad version {version!r}")
    if not serial.isdigit():
        sys.exit(f"sysrelease: bad serial {serial!r}")
    if len(notes) > NOTES_MAX or any(ord(ch) < 32 for ch in notes):
        sys.exit("sysrelease: the notes must be one short line")
    secret = repo.read_key(key)
    boards = []
    for spec in args[5:]:
        board, _, files = spec.partition("=")
        kernel, _, cpio = files.partition(",")
        if board not in BOARDS or not kernel or not cpio:
            sys.exit(f"sysrelease: expected BOARD=KERNEL,CPIO with BOARD one of {', '.join(BOARDS)}: {spec}")
        if board == "wyse" and (not kernel.endswith("bramble-wyse.img") or not cpio.endswith("bramble-firmware.cpio")):
            sys.exit("sysrelease: the wyse files must be bramble-wyse.img and bramble-firmware.cpio")
        if board in [b[0] for b in boards]:
            sys.exit(f"sysrelease: {board} is listed twice")
        boards.append((board, kernel, cpio))
    for board, kernel, cpio in boards:
        release(out, secret, version, int(serial), board, kernel, cpio, notes)
    print(f"sysrelease: {out} is ready; key {repo.public_key(secret).hex()}; nothing was published")


if __name__ == "__main__":
    main()
