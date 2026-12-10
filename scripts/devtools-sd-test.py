#!/usr/bin/env python3
import base64
import importlib.util
import os
import re
import subprocess
import sys
import tempfile
import time

here = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("sd", os.path.join(here, "apps-sd-test.py"))
sd = importlib.util.module_from_spec(spec)
spec.loader.exec_module(sd)

HELLO = b'#include <stdio.h>\n#include <string.h>\nint main(void) {\n    char word[16];\n    strcpy(word, "gcc");\n    printf("hello from %s on the card\\n", word);\n    return 3;\n}\n'


def push(g, path, data):
    g.run(f": > {path}", [], 0)
    text = base64.b64encode(data).decode()
    for i in range(0, len(text), 240):
        g.run(f"echo {text[i:i + 240]} | base64 -d >> {path}", [], 0)


def timed(g, command, expect, status, seconds):
    start = time.time()
    g.run(command, expect, status, seconds)
    return time.time() - start


def main():
    cpio, qemu = sys.argv[1], sys.argv[2:]
    tmp = tempfile.mkdtemp(prefix="bramble-devtools-sd-")
    card = sd.card(tmp)
    subprocess.run([sys.executable, "-I", os.path.join(here, "fatput.py"), card, str(sd.START), os.path.abspath(cpio), "bramble-devtools.cpio"], check=True)
    sd.inspect(tmp, card)
    g = sd.Guest(qemu, tmp, card)
    g.deadline = time.time() + 3600
    try:
        sd.login(g)
        if not re.search(rb"the developer tools in bramble-devtools.cpio are in /usr", g.out):
            sd.fail("the developer tools were not mounted at /usr")
        g.run("ls /usr/bin", ["gcc", "g++", "as", "ld"], 0)
        g.run("gcc --version", ["gcc (GCC) 16.2.0"], 0, 300)
        g.run("echo layered > /usr/bin/new && cat /usr/bin/new && rm /usr/bin/new", ["\nlayered"], 0)
        g.run("rm /usr/bin/gcc", ["Read-only file system"], 1)
        push(g, "/root/hello.c", HELLO)
        first = timed(g, "gcc -O2 /root/hello.c -o /root/hello", [], 0, 600)
        second = timed(g, "gcc -O2 /root/hello.c -o /root/hello2", [], 0, 600)
        g.run("ls -l /root/hello", ["-rwx------"], 0)
        g.run("/root/hello", ["hello from gcc on the card"], 3)
        g.run("/root/hello2", ["hello from gcc on the card"], 3)
        sd.poweroff(g)
    finally:
        g.close()
    sd.inspect(tmp, card)
    print(f"\nPASS: bramble-devtools.cpio on the boot partition was mounted under /usr, took a new file in the layer in memory above it, refused to remove its own files, and gcc built a program that ran (first compile {first:.1f} s, second {second:.1f} s); fsck_msdos found the card clean")


if __name__ == "__main__":
    main()
