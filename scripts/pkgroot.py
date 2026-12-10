#!/usr/bin/env python3
import hashlib
import os
import struct
import sys

MAGIC = b"BRAMBLE\0"


def unpack(path, root):
    data = open(path, "rb").read()
    if data[:8] != MAGIC or struct.unpack_from("<H", data, 8)[0] != 2:
        sys.exit(f"pkgroot: {path} is not a package of files")
    if hashlib.sha512(data[:-64]).digest() != data[-64:]:
        sys.exit(f"pkgroot: {path} fails its checksum")
    m_at, m_len, l_at, l_len, d_at, d_len = struct.unpack_from("<6I", data, 44)
    manifest = dict(line.split(" = ", 1) for line in data[m_at:m_at + m_len].decode().splitlines())
    offset = d_at
    for line in data[l_at:l_at + l_len].decode().splitlines():
        mode, size, name = line.split(" ", 2)
        parts = name.split("/")
        if parts[0] != "usr" or any(p in ("", ".", "..") for p in parts):
            sys.exit(f"pkgroot: {path}: bad path {name}")
        target = os.path.join(root, *parts)
        os.makedirs(os.path.dirname(target), exist_ok=True)
        with open(target, "wb") as f:
            f.write(data[offset:offset + int(size)])
        os.chmod(target, int(mode, 8))
        offset += int(size)
    if offset != d_at + d_len:
        sys.exit(f"pkgroot: {path}: sizes do not add up")
    return manifest["name"], manifest["version"]


def main():
    if len(sys.argv) < 3:
        sys.exit("usage: pkgroot.py ROOT PACKAGE...")
    root = sys.argv[1]
    for path in sys.argv[2:]:
        name, version = unpack(path, root)
        print(f"{name} {version}")


if __name__ == "__main__":
    main()
