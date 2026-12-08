#!/usr/bin/env python3
import os
import sys


def entry(name, data, mode):
    name = name.encode() + b"\0"
    fields = [0, mode, 0, 0, 1, 0, len(data), 0, 0, 0, 0, len(name), 0]
    head = b"070701" + b"".join(b"%08X" % f for f in fields) + name
    head += b"\0" * (-len(head) % 4)
    return head + data + b"\0" * (-len(data) % 4)


def main():
    if len(sys.argv) < 3:
        sys.exit("usage: mkcpio.py OUT.cpio NAME=PATH...")
    out = b""
    for arg in sys.argv[2:]:
        name, _, path = arg.partition("=")
        if os.path.isdir(path):
            files = [(f"{name}/{f}", os.path.join(path, f)) for f in sorted(os.listdir(path))]
        else:
            files = [(name, path)]
        for archive_name, file_path in files:
            if os.path.isfile(file_path):
                with open(file_path, "rb") as f:
                    out += entry(archive_name, f.read(), 0o100444)
    out += entry("TRAILER!!!", b"", 0)
    with open(sys.argv[1], "wb") as f:
        f.write(out)


main()
