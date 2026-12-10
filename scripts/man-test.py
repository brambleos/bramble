#!/usr/bin/env python3
import importlib.util
import os
import re
import shutil
import subprocess
import sys
import time

here = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("apps_test", os.path.join(here, "apps-test.py"))
at = importlib.util.module_from_spec(spec)
spec.loader.exec_module(at)

APPS = ["man", "apropos", "whatis", "makewhatis", "mandoc", "less", "manpty"]


def fail(why):
    print(f"\nFAIL: {why}")
    raise SystemExit(1)


def builtins(source):
    with open(source) as f:
        text = f.read()
    table = text[text.index("pub const COMMANDS"):text.index("];", text.index("pub const COMMANDS"))]
    return sorted(set(re.findall(r'^\s*\("([^"]+)",', table, re.M)))


def documented(pages):
    names = set()
    for sec in os.listdir(pages):
        folder = os.path.join(pages, sec)
        if not (sec.startswith("man") and os.path.isdir(folder)):
            continue
        for file in os.listdir(folder):
            with open(os.path.join(folder, file)) as f:
                head = re.search(r"^\.Sh NAME\n(.*?)^\.Nd ", f.read(), re.M | re.S)
            for line in (head.group(1) if head else "").splitlines():
                if line.startswith(".Nm "):
                    names.add(line[4:].split(" ,")[0].replace("\\&", "").strip())
    return names


def make_initrd(apps_dir, man_dir, cpio):
    stage = cpio + ".d"
    shutil.rmtree(stage, ignore_errors=True)
    os.makedirs(os.path.join(stage, "usr", "share"))
    shutil.copytree(man_dir, os.path.join(stage, "usr", "share", "man"))
    apps = [f"apps/{a}.app={os.path.join(apps_dir, a + '.app')}" for a in APPS]
    subprocess.run([sys.executable, "-I", os.path.join(here, "mkcpio.py"), cpio] + apps + [f"usr=@{os.path.join(stage, 'usr')}"], check=True)


def main():
    apps_dir, man_dir, pages, source, cpio, qemu = sys.argv[1], sys.argv[2], sys.argv[3], sys.argv[4], sys.argv[5], sys.argv[6:]
    missing = [a for a in APPS if not os.path.isfile(os.path.join(apps_dir, f"{a}.app"))]
    if missing:
        fail(f"missing {', '.join(m + '.app' for m in missing)}")
    if not os.path.isfile(os.path.join(man_dir, "mandoc.db")):
        fail(f"no {man_dir}/mandoc.db; the page index was not built")
    names = builtins(source)
    have = documented(pages)
    unpaged = [n for n in names + ["sh"] if n not in have]
    if unpaged:
        fail(f"built-in commands without a page in {pages}: {', '.join(unpaged)}")
    make_initrd(apps_dir, man_dir, cpio)
    g = at.Guest(qemu)
    results = []
    try:
        if not g.wait(rb"bramble login: ", 180, 0):
            fail("no login prompt")
        g.send("root\r")
        time.sleep(0.3)
        g.send("root\r")
        if not g.wait(re.escape(at.PROMPT), 30, 0):
            fail("root could not log in over serial")

        g.check("man -w ls", ["/usr/share/man/man1/ls.1"], 0)
        text = g.check("manpty 'list directory contents' ls", ["manpty ok"], 0, seconds=120)
        results.append("man ls through less on a pty: " + re.search(r"manpty: ([^\r\n]*)", text).group(1))

        text = g.check("man -k package", ["pkg(8)"], 0)
        results.append(f"man -k package lists {len(re.findall(r'\(\d\)', text))} pages, pkg(8) among them")
        g.check("whatis pkg", ["pkg(8)"], 0)
        g.check("apropos -s 8 mount", ["mount(8)", "umount(8)"], 0)

        text = g.check("man 7 bramble | cat", ["BRAMBLE(7)", "Bramble"], 0)
        g.check("man hier | cat", ["HIER(7)", "The users' home folders."], 0)
        results.append("man 7 bramble and man hier render")
        g.check("man -w zsh zshbuiltins chsh; man chsh | cat", ["/usr/share/man/man1/zsh.1", "/usr/share/man/man1/zshbuiltins.1", "/usr/share/man/man1/chsh.1", "CHSH(1)", "the shells that may be chosen"], 0)
        results.append("zsh's own pages and chsh(1) are there")

        apps = set(re.findall(r" (\S+) -> /(?:Applications|Packages)/", g.check("ls -l /bin", [], 0)))
        listed = g.check("ls -1 /bin", [], 0).split()
        listed = sorted(n for n in listed if re.fullmatch(r"[\w.:\[\]-]+", n) and n not in apps)
        if "ls" not in listed:
            fail(f"ls -1 /bin gave {listed!r}")
        for i in range(0, len(listed), 40):
            batch = listed[i:i + 40]
            words = " ".join(f"'{n}'" for n in batch)
            text = g.check(f"man -w {words}", [], 0)
            paths = re.findall(r"/usr/share/man/man\d/[^\s]+", text)
            if len(paths) != len(batch):
                fail(f"man -w found {len(paths)} pages for {len(batch)} commands: {text.strip()!r}")
        results.append(f"all {len(listed)} commands in /bin have a page; {len(apps)} links to apps left out")

        start = len(g.out)
        g.send("poweroff\r")
        g.wait(rb"input test: done", 20, start)
        g.proc.wait(timeout=20)
    finally:
        g.close()
    print("\nman: " + "; ".join(results))
    print(f"\nPASS: man, apropos and whatis on {len(names)} built-in commands")
    return 0


if __name__ == "__main__":
    sys.exit(main())
