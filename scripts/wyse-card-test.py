#!/usr/bin/env python3
"""Do the everyday programs of the stick run on the Wyse?

Boots the stick once, logs in at the serial console and runs one command for each
command-line tool family that make card-apps puts on it, plus the checks that say where
the programs are: the tools in /usr/bin, the large apps installed as packages, the SSH
server at /Applications. Every row compares the output with what it must be.

usage: wyse-card-test.py STICK [--log FILE]
"""
import argparse, importlib.util, os, re, shutil, tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("login", os.path.join(HERE, "wyse-login-test.py"))
login = importlib.util.module_from_spec(spec)
spec.loader.exec_module(login)

# name, command, what the output must have
ROWS = [
    ("awk", "echo 3 4 | awk '{print $1*$2}'", r"^12$"),
    ("bc", "echo '2^70' | bc", r"^1180591620717411303424$"),
    ("dc", "echo '6 7 * p' | dc", r"^42$"),
    ("sed", "echo bramble | sed s/amb/umb/", r"^brumble$"),
    ("xargs", "echo a b c | xargs -n1 echo row", r"row a\nrow b\nrow c"),
    ("a program's bytes unchanged", "echo /usr/bin/less > /tmp/l; xargs cat < /tmp/l | sha256sum; sha256sum /usr/bin/less", r"^([0-9a-f]{64})[^\n]*\n\1"),
    ("diff", "echo 1 > /tmp/a; echo 2 > /tmp/b; diff /tmp/a /tmp/b", r"-1\n\+2|< 1\n---\n> 2"),
    ("split", "cd /tmp; echo split-ok > s; split -b 4 s part.; cat part.aa part.ab part.ac; cd", r"^split-ok$"),
    ("bzip2", "echo squeeze-ok | bzip2 -c | bunzip2 -c", r"^squeeze-ok$"),
    ("xz", "echo xz-ok | xz -c | unxz -c", r"^xz-ok$"),
    ("less", "less --version | sed -n 1p", r"^less \d+"),
    ("vim", "vim --version | sed -n 1p", r"^VIM - Vi IMproved \d"),
    ("nano", "nano --version | sed -n 1p", r"GNU nano, version \d"),
    ("lua", "lua -e 'print(6*7)'", r"^42$"),
    ("sqlite3", "sqlite3 -list :memory: 'select 6*7'", r"^42$"),
    ("jq", "echo '{\"a\":[1,2]}' | jq -M .a[1]", r"^2$"),
    ("make", "make --version | sed -n 1p", r"^GNU Make \d"),
    ("man", "man -w less", r"^/usr/share/man/man1/less\.1"),
    ("time zones", "ls /usr/share/zoneinfo/Europe/London", r"Europe/London"),
    ("tools in place", "ls /usr/bin/less /usr/bin/vim", r"/usr/bin/less\s+/usr/bin/vim"),
    ("player and preview installed", "ls /Packages/player.app /Packages/preview.app", r"/Packages/player\.app\s+/Packages/preview\.app"),
    ("SSH server is there", "ls /Applications/dropbear.app", r"/Applications/dropbear\.app|^dropbear\.app"),
]
BAD = re.compile(r"panic!|TRIPLE FAULT|exception 0x|core dumped|Segmentation", re.I)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("stick")
    ap.add_argument("--log")
    a = ap.parse_args()
    work = tempfile.mkdtemp(prefix="wyse-card-")
    failed = 0
    m = None
    try:
        stick = os.path.join(work, "stick.img")
        shutil.copyfile(a.stick, stick)
        for name, size in (("emmc-test.img", 256 << 20), ("sata-test.img", 1 << 30)):
            with open(os.path.join(work, name), "wb") as f:
                f.truncate(size)
        m = login.Machine(stick, work, 0)
        m.wait(r"bramble login:", 180)
        m.type("root")
        m.wait("Password:", 10)
        m.type("root")
        m.wait(login.PROMPT, 30)
        if not re.search(r"pkg: installed \d+ of", m.text):
            m.wait(r"pkg: installed \d+ of \d+ packages", 120)
        for i, (name, cmd, want) in enumerate(ROWS):
            m.type(f"{cmd}; echo row-{i}-done=$?")
            m.wait(rf"row-{i}-done=\$\?", 30)
            start = m.at
            m.wait(rf"\nrow-{i}-done=\d+", 60)
            got = m.text[start:m.at]
            ok = re.search(want, got, re.M) and not BAD.search(got)
            failed += not ok
            print(f"{'PASS' if ok else 'FAIL'}  {name}")
            if not ok:
                print("      " + got.strip()[-400:].replace("\n", "\n      "))
        boot = m.text
        for what in (r"initrd: published .*", r"mount: usb\S+ bramble-packages.*", r"pkg: \d+ packages are read in place.*", r"pkg: installed .*"):
            for line in re.findall(what, boot)[:1]:
                print("      " + line)
    finally:
        if a.log and m:
            open(a.log, "w").write(m.text)
        if m:
            m.proc.kill()
            m.proc.wait()
        shutil.rmtree(work, ignore_errors=True)
    print(f"{'FAIL' if failed else 'PASS'}: {len(ROWS) - failed} of {len(ROWS)} rows")
    return 1 if failed else 0


raise SystemExit(main())
