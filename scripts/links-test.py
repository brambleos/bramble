#!/usr/bin/env python3
import importlib.util
import os
import shutil
import subprocess
import sys
import tempfile

spec = importlib.util.spec_from_file_location("persist", os.path.join(os.path.dirname(os.path.abspath(__file__)), "persist-test.py"))
base = importlib.util.module_from_spec(spec)
spec.loader.exec_module(base)

PROMPT = "root@bramble:~# "


def run(g, command, seconds=20):
    start = len(g.out)
    g.serial(command + "\n")
    end = None
    deadline = seconds
    while deadline > 0:
        g.pump(None, 0.2)
        deadline -= 0.2
        i = g.out.find(PROMPT.encode(), start + len(command))
        if i >= 0:
            end = i
            break
    if end is None:
        raise AssertionError(f"no prompt after {command!r}")
    lines = g.out[start:end].decode(errors="replace").replace("\r", "").split("\n")
    while lines and lines[0].strip() != command:
        lines.pop(0)
    return [l for l in lines[1:] if l != ""]


def same(g, command, want):
    got = run(g, command)
    if got != want:
        raise AssertionError(f"{command!r}: got {got!r}, expected {want!r}")


def first_boot(g):
    g.expect("keeps every folder on the card", "the card store was not used", 90)
    g.expect("desktop: ", "the desktop did not start", 90)
    g.pump(None, 1.0)
    g.shell()
    g.expect(PROMPT, "no serial shell prompt", 20)
    run(g, "cd /root")
    same(g, "echo hello > a.txt", [])
    same(g, "ln -s a.txt sl", [])
    same(g, "cat sl", ["hello"])
    same(g, "readlink sl", ["a.txt"])
    same(g, "readlink -f sl", ["/root/a.txt"])
    same(g, "realpath sl", ["/root/a.txt"])
    ls = run(g, "ls -l sl")
    if len(ls) != 1 or not ls[0].startswith("lrwxrwxrwx ") or not ls[0].endswith(" sl -> a.txt"):
        raise AssertionError(f"ls -l does not show the link: {ls!r}")
    if "sl@" not in " ".join(run(g, "ls -F")):
        raise AssertionError("ls -F does not mark the link with @")
    same(g, "test -L sl && echo link", ["link"])
    same(g, "test -L a.txt || echo plain", ["plain"])
    st = run(g, "stat sl")
    if "  File: sl -> a.txt" not in st or not any("symbolic link" in l for l in st):
        raise AssertionError(f"stat does not describe the link: {st!r}")

    same(g, "ln a.txt hard", [])
    ls = run(g, "ls -l a.txt hard")
    if len(ls) != 2 or any(l.split()[1] != "2" for l in ls):
        raise AssertionError(f"the hard link count is not 2: {ls!r}")
    same(g, "echo more >> hard", [])
    same(g, "cat a.txt", ["hello", "more"])
    same(g, "rm a.txt", [])
    same(g, "cat hard", ["hello", "more"])
    same(g, "cat sl", ["cat: sl: No such file or directory"])
    same(g, "ls -l hard | cut -c12-13", ["1 "])

    same(g, "mkdir d", [])
    same(g, "ln -s d dl", [])
    same(g, "echo x > dl/in.txt", [])
    same(g, "cat d/in.txt", ["x"])
    same(g, "ls dl", ["in.txt"])
    same(g, "cd dl && pwd && cd /root", ["/root/d"])
    same(g, "rm dl", [])
    same(g, "ls d", ["in.txt"])
    same(g, "ln -s in.txt d/inl", [])
    same(g, "cp -r d d2", [])
    same(g, "readlink d2/inl", ["in.txt"])
    same(g, "cat d2/inl", ["x"])
    same(g, "find /root/d2 -type l", ["/root/d2/inl"])
    same(g, "mv sl sl2", [])
    same(g, "readlink sl2", ["a.txt"])
    same(g, "ln -sf hard sl2", [])
    same(g, "cat sl2", ["hello", "more"])
    same(g, "ln -sv /root/hard d", ["'d/hard' -> '/root/hard'"])
    same(g, "cat d/hard", ["hello", "more"])

    same(g, "ln -s loop1 loop2", [])
    same(g, "ln -s loop2 loop1", [])
    same(g, "cat loop1", ["cat: loop1: Too many levels of symbolic links"])
    same(g, "ln -s x sl2", ["ln: failed to create symbolic link 'sl2': File exists"])
    same(g, "ln d dhard", ["ln: failed to create hard link 'dhard' => 'd': Operation not permitted"])

    same(g, "ln -s /root/hard /tmp/t", [])
    same(g, "cat /tmp/t", ["hello", "more"])
    same(g, "ls -l /tmp/t | cut -c1", ["l"])
    same(g, "ln hard /tmp/h", ["ln: failed to create hard link '/tmp/h' => 'hard': Invalid cross-device link"])
    same(g, "echo t > /tmp/f && ln /tmp/f /tmp/g", ["ln: failed to create hard link '/tmp/g' => '/tmp/f': this disk cannot hold hard links"])

    same(g, "sync", [])
    g.serial("poweroff\n")
    g.expect("Shutting down", "poweroff did not start")
    g.pump(None, 1.0)


def second_boot(g):
    g.expect("keeps every folder on the card", "the card store was not used at the second boot", 90)
    g.expect("desktop: ", "the desktop did not start", 90)
    g.pump(None, 1.0)
    g.shell()
    g.expect(PROMPT, "no serial shell prompt", 20)
    run(g, "cd /root")
    same(g, "readlink sl2", ["hard"])
    same(g, "cat sl2", ["hello", "more"])
    same(g, "readlink d2/inl", ["in.txt"])
    same(g, "readlink loop1", ["loop2"])
    same(g, "ls -l hard | cut -c1-12", ["-rw-r--r-- 1"])
    same(g, "ln hard hard2 && ls -l hard2 | cut -c12", ["2"])
    same(g, "rm hard2 sl2 loop1 loop2", [])
    same(g, "test -e hard && echo kept", ["kept"])
    same(g, "sync", [])
    g.serial("poweroff\n")
    g.expect("Shutting down", "poweroff did not start")
    g.pump(None, 1.0)


def check_store(tmp, path):
    part = os.path.join(tmp, "check.img")
    with open(path, "rb") as f:
        f.seek(base.START * 512)
        open(part, "wb").write(f.read(base.SECTORS * 512))
    check = subprocess.run([os.environ["FS_HOST"], tmp, "store", "--only", part], capture_output=True, text=True)
    os.remove(part)
    print(check.stdout)
    if check.returncode != 0:
        raise AssertionError("the store failed its check:\n" + check.stdout + check.stderr)
    for want in ["/root/hard", "/root/d2/inl", "/root/d/hard"]:
        if want not in check.stdout:
            raise AssertionError(f"{want} is not in the store listing")


def main():
    qemu = sys.argv[1:]
    tmp = tempfile.mkdtemp(prefix="bramble-links-")
    try:
        sd = base.card(tmp)
        for step in (first_boot, second_boot):
            g = base.Guest(qemu, tmp, sd)
            try:
                step(g)
            finally:
                g.close()
        check_store(tmp, sd)
    except AssertionError as e:
        print(f"\nFAIL: {e}")
        return 1
    finally:
        shutil.rmtree(tmp, ignore_errors=True)
    print()
    print("PASS: symbolic and hard links on the card store: ln -s/-f/-v, readlink -f, realpath, ls -l/-F, stat, test -L, links to folders, cp -r keeps links, find -type l, mv, loops refused, cross-device refused, kept across a reboot, store check clean")
    return 0


if __name__ == "__main__":
    sys.exit(main())
