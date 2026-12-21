#!/usr/bin/env python3
"""Cut a card-sized stick image into the two parts that hold data.

usage: python3 -I cardparts.py FULL.img OUT

OUT.img is the first 512 MiB, OUT.tail the last MiB (the backup GPT). Everything between them
must be empty: a card keeps what it held before, so data outside the two parts would be lost
without a word. This is checked, and the image is refused if it is not so.
"""
import os, sys

MIB, HEAD = 1 << 20, 512
full, out = sys.argv[1:]
with open(full, "rb") as f:
    size = f.seek(0, 2)
    if size % MIB or size <= (HEAD + 1) * MIB:
        sys.exit(f"{full}: {size} bytes is no card-sized image")
    at, end = HEAD * MIB, size - MIB
    while at < end:
        try:
            at = os.lseek(f.fileno(), at, os.SEEK_DATA)
        except OSError:
            break
        if at >= end:
            break
        f.seek(at)
        if any(f.read(min(MIB, end - at))):
            sys.exit(f"{full}: data at MiB {at // MIB}, outside the first {HEAD} and the last")
        at += MIB
    for name, start, n in ((out + ".img", 0, HEAD), (out + ".tail", size // MIB - 1, 1)):
        f.seek(start * MIB)
        with open(name, "wb") as o:
            for _ in range(n):
                o.write(f.read(MIB))
        print(f"wrote {name}: {n} MiB, belongs at MiB {start}")
