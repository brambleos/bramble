#!/usr/bin/env python3
import os
import stat
import sys


def entry(name, data, mode):
    name = name.encode() + b"\0"
    fields = [0, mode, 0, 0, 1, 0, len(data), 0, 0, 0, 0, len(name), 0]
    head = b"070701" + b"".join(b"%08X" % f for f in fields) + name
    head += b"\0" * (-len(head) % 4)
    return head + data + b"\0" * (-len(data) % 4)


def tree(out, name, root):
    for here, dirs, files in os.walk(root):
        dirs.sort()
        rel = os.path.relpath(here, root)
        base = name if rel == "." else f"{name}/{rel}"
        out.write(entry(base, b"", 0o040555))
        for f in sorted(files + [d for d in dirs if os.path.islink(os.path.join(here, d))]):
            path = os.path.join(here, f)
            st = os.lstat(path)
            if stat.S_ISLNK(st.st_mode):
                out.write(entry(f"{base}/{f}", os.readlink(path).encode(), 0o120777))
            elif stat.S_ISREG(st.st_mode):
                with open(path, "rb") as fh:
                    out.write(entry(f"{base}/{f}", fh.read(), 0o100555 if st.st_mode & 0o111 else 0o100444))


def main():
    if len(sys.argv) < 3:
        sys.exit("usage: mkcpio.py OUT.cpio NAME=PATH... (NAME=@DIR keeps the whole tree)")
    with open(sys.argv[1], "wb") as out:
        for arg in sys.argv[2:]:
            name, _, path = arg.partition("=")
            if path.startswith("@"):
                tree(out, name, path[1:])
                continue
            if os.path.isdir(path):
                files = [(f"{name}/{f}", os.path.join(path, f)) for f in sorted(os.listdir(path))]
            else:
                files = [(name, path)]
            for archive_name, file_path in files:
                if os.path.isfile(file_path):
                    with open(file_path, "rb") as f:
                        out.write(entry(archive_name, f.read(), 0o100444))
        out.write(entry("TRAILER!!!", b"", 0))
        out.write(b"\0" * (-out.tell() % 4096))


main()
