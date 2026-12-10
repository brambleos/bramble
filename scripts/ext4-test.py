#!/usr/bin/env python3
import hashlib
import importlib.util
import os
import random
import shutil
import struct
import subprocess
import sys
import tempfile

spec = importlib.util.spec_from_file_location("commands", os.path.join(os.path.dirname(os.path.abspath(__file__)), "commands-test.py"))
base = importlib.util.module_from_spec(spec)
spec.loader.exec_module(base)

SBIN = ["/opt/homebrew/opt/e2fsprogs/sbin", "/usr/local/opt/e2fsprogs/sbin"]
START = 2048
V = "/Volumes/MAIN"


def tool(name):
    found = shutil.which(name)
    if found:
        return found
    for d in SBIN:
        p = os.path.join(d, name)
        if os.path.exists(p):
            return p
    print(f"FAIL: {name} not found; install e2fsprogs (brew install e2fsprogs)")
    raise SystemExit(1)


def sh(*args, check=True):
    r = subprocess.run([tool(args[0]), *args[1:]], capture_output=True)
    if check and r.returncode != 0:
        raise AssertionError(f"{' '.join(args)} failed: {r.stdout.decode(errors='replace')}{r.stderr.decode(errors='replace')}")
    return r.stdout.decode(errors="replace") + r.stderr.decode(errors="replace")


def mkfs(path, mb, args, src=None):
    with open(path, "wb") as f:
        f.truncate(mb << 20)
    extra = ["-d", src] if src else []
    sh("mke2fs", "-F", "-q", *args, *extra, path)


def sha(b):
    return hashlib.sha256(b).hexdigest()


def fail(why):
    print(f"\nFAIL: {why}")
    raise SystemExit(1)


def write(path, data):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "wb") as f:
        f.write(data)


def main_source(tmp, rng):
    src = os.path.join(tmp, "main-src")
    files = {}
    for i, n in enumerate([0, 1, 100, 4095, 4096, 4097, 70000, 1 << 20]):
        files[f"small/s{i}.bin"] = rng.randbytes(n)
    files["big.bin"] = rng.randbytes((6 << 20) + 123)
    files["names/Zażółć gęślą jaźń.txt"] = "zażółć\n".encode()
    files["names/日本語.txt"] = "日本語\n".encode()
    files["deep/a/b/c/d/e/f/bottom.txt"] = b"bottom\n"
    for i in range(300):
        files[f"many/e{i:05}"] = f"{i}\n".encode()
    for i in range(400):
        files[f"frag/f{i:03}"] = rng.randbytes(4096)
    for k, v in files.items():
        write(os.path.join(src, k), v)
    os.symlink("small/s1.bin", os.path.join(src, "fast"))
    os.symlink("x/" * 60 + "target", os.path.join(src, "slow"))
    os.link(os.path.join(src, "small/s2.bin"), os.path.join(src, "hard"))
    return src, files


def main_image(tmp, rng):
    src, files = main_source(tmp, rng)
    part = os.path.join(tmp, "main-part.img")
    mkfs(part, 160, ["-t", "ext4", "-b", "4096", "-L", "MAIN"], src)
    sh("e2fsck", "-fyD", part, check=False)
    cmds = os.path.join(tmp, "frag.cmds")
    with open(cmds, "w") as f:
        for i in range(0, 400, 2):
            f.write(f"rm /frag/f{i:03}\n")
    sh("debugfs", "-w", "-f", cmds, part)
    for i in range(0, 400, 2):
        del files[f"frag/f{i:03}"]
    data = open(part, "rb").read()
    path = os.path.join(tmp, "main.img")
    mbr = bytearray(512)
    mbr[446:462] = bytes([0, 0, 0, 0, 0x83, 0, 0, 0]) + struct.pack("<II", START, len(data) // 512)
    mbr[510:512] = b"\x55\xaa"
    with open(path, "wb") as f:
        f.write(mbr)
        f.write(bytes((START - 1) * 512))
        f.write(data)
        f.write(bytes(1 << 20))
    os.remove(part)
    return path, files, len(data)


def journal_image(tmp):
    src = os.path.join(tmp, "journal-src")
    write(os.path.join(src, "a.txt"), b"a" * 4096)
    write(os.path.join(src, "b.txt"), b"b" * 4096)
    path = os.path.join(tmp, "journal.img")
    mkfs(path, 48, ["-t", "ext4", "-b", "4096", "-L", "JOURNAL"], src)
    blocks = []
    for name in ("a.txt", "b.txt"):
        out = sh("debugfs", "-R", f"bmap /{name} 0", path)
        blocks.append(next(int(l) for l in out.split() if l.isdigit()))
    data = os.path.join(tmp, "journal-data.bin")
    write(data, b"N" * 8192)
    cmds = os.path.join(tmp, "journal.cmds")
    with open(cmds, "w") as f:
        f.write(f"jo -c\njw -b {blocks[0]},{blocks[1]} {data}\njw -r {blocks[1]}\njc\n")
    sh("debugfs", "-w", "-f", cmds, path)
    if "needs_recovery" not in sh("dumpe2fs", "-h", path):
        fail("debugfs did not leave a journal that needs recovery")
    return path


def old_image(tmp):
    src = os.path.join(tmp, "old-src")
    write(os.path.join(src, "readme.txt"), b"an ext2 volume\n")
    write(os.path.join(src, "dir/inner.txt"), b"inner\n")
    path = os.path.join(tmp, "old.img")
    mkfs(path, 16, ["-t", "ext2", "-L", "OLD"], src)
    return path


def ro_image(tmp):
    path = os.path.join(tmp, "ro.img")
    mkfs(path, 16, ["-t", "ext4", "-O", "quota", "-L", "RO"])
    return path


def clean(path, why):
    r = subprocess.run([tool("e2fsck"), "-fn", path], capture_output=True, text=True)
    if r.returncode != 0 or "skipping journal" in r.stdout + r.stderr:
        fail(f"{why}: e2fsck -fn found problems:\n{r.stdout}{r.stderr}")
    h = sh("dumpe2fs", "-h", path)
    for line in h.splitlines():
        if line.startswith("Filesystem features:") and "needs_recovery" in line:
            fail(f"{why}: needs_recovery is still set")
        if line.startswith("Journal start:") and line.split(":")[1].strip() != "0":
            fail(f"{why}: the journal is not empty")
        if line.startswith("Filesystem state:") and line.split(":")[1].strip() != "clean":
            fail(f"{why}: {line}")


class Guest(base.Guest):
    def lines(self, command, seconds=60):
        start = len(self.out)
        self.write(command + "\r")
        if not self.pump("# ", seconds, start):
            self.fail(f"no prompt after {command!r}")
        end = self.out.index(b"# ", start)
        return self.out[start:end].decode(errors="replace").split("\r\n")[1:-1]

    def sums(self, files):
        for name, data in files.items():
            if name.startswith(("many/", "frag/")) and not name.endswith(("e00007", "f001")):
                continue
            self.check(f"sha256sum '{V}/{name}'", [f"{sha(data)}  {V}/{name}"], f"reading {name}")


def guest_main(g, files):
    g.check(f"test -d {V} && echo yes", ["yes"], "MAIN was not mounted")
    g.sums(files)
    g.check(f"readlink {V}/fast", ["small/s1.bin"], "a fast symlink")
    g.check(f"readlink {V}/slow", ["x/" * 60 + "target"], "a slow symlink")
    g.check(f"sha256sum {V}/fast", [f"{sha(files['small/s1.bin'])}  {V}/fast"], "reading through a symlink")
    g.check(f"ls -l {V}/hard | cut -c1-12", ["-rw-r--r-- 2"], "a hard link from mkfs")
    g.check(f"ls {V}/many | head -2", ["e00000", "e00001"], "an indexed folder lists in order")
    g.check(f"ls {V}/many | tail -1", ["e00299"], "the end of an indexed folder")
    g.check(f"find {V}/deep -type f", [f"{V}/deep/a/b/c/d/e/f/bottom.txt"], "find in a deep tree")
    g.check(f"cat '{V}/names/Zażółć gęślą jaźń.txt'", ["zażółć"], "a Polish file name")
    g.check(f"echo hello ext4 > {V}/new.txt && echo more >> {V}/new.txt && cat {V}/new.txt", ["hello ext4", "more"], "writing and appending")
    g.check(f"cp {V}/big.bin {V}/copy.bin && sha256sum {V}/copy.bin", [f"{sha(files['big.bin'])}  {V}/copy.bin"], "copying a large file into fragmented space", 120)
    g.check(f"mkdir -p {V}/a/b/c && mv {V}/new.txt {V}/a/b/c/moved.txt && mv {V}/a {V}/many/a", [], "mkdir -p and moving a folder")
    g.check(f"cat {V}/many/a/b/c/moved.txt", ["hello ext4", "more"], "reading a moved file")
    g.check(f"rm {V}/small/s3.bin && rm -r {V}/deep", [], "rm and rm -r")
    g.check(f"test -e {V}/deep || echo gone", ["gone"], "a removed tree")
    g.check(f"ln -s ../copy.bin {V}/small/to-copy && ln -s {'long/' * 30}end {V}/slow2", [], "ln -s fast and slow")
    g.check(f"readlink {V}/slow2", ["long/" * 30 + "end"], "reading a new slow symlink")
    g.check(f"ln {V}/copy.bin {V}/copy-hard && ls -l {V}/copy-hard | cut -c1-12", ["-rw-r--r-- 2"], "a new hard link")
    g.check(f"chmod 600 {V}/copy.bin && ls -l {V}/copy-hard | cut -c1-10", ["-rw-------"], "chmod through a hard link")
    g.check(f"mv {V}/small/s4.bin {V}/small/s5.bin && sha256sum {V}/small/s5.bin", [f"{sha(files['small/s4.bin'])}  {V}/small/s5.bin"], "renaming over a file")
    g.check(f"seq 1 30000 > {V}/seq.txt && tail -1 {V}/seq.txt", ["30000"], "writing a longer text file")
    g.check(f"rm {V}/many/e00010 {V}/many/e00011 && touch {V}/many/fresh && ls {V}/many | tail -1", ["fresh"], "changing an indexed folder")
    g.check(f"cp -r {V}/names {V}/names2 && cat {V}/names2/日本語.txt", ["日本語"], "cp -r")
    g.check(f"rm {V}/frag/f001 {V}/frag/f003", [], "removing small files")
    out = g.lines(f"echo x > {V}/many/a/b/c; echo rc=$?")
    if out[-1] != "rc=1" or not any("Is a directory" in l for l in out):
        g.fail(f"writing to a folder: {out!r}")


def guest_others(g):
    g.check("sha256sum /Volumes/JOURNAL/a.txt", [f"{sha(b'N' * 4096)}  /Volumes/JOURNAL/a.txt"], "the journal was replayed at mount")
    g.check("sha256sum /Volumes/JOURNAL/b.txt", [f"{sha(b'b' * 4096)}  /Volumes/JOURNAL/b.txt"], "a revoked block stayed as it was")
    g.check("echo after replay > /Volumes/JOURNAL/after.txt", [], "writing after the replay")
    g.check("cat /Volumes/OLD/readme.txt", ["an ext2 volume"], "reading ext2")
    g.check("echo changed > /Volumes/OLD/readme.txt && mv /Volumes/OLD/readme.txt /Volumes/OLD/renamed.txt && rm /Volumes/OLD/dir/inner.txt && rmdir /Volumes/OLD/dir", [], "writing ext2")
    out = g.lines("echo x > /Volumes/RO/x; echo rc=$?")
    if out[-1] != "rc=1" or not any("Read-only file system" in l for l in out):
        g.fail(f"a read-only volume took a write: {out!r}")


def main():
    qemu = sys.argv[1:]
    tmp = tempfile.mkdtemp(prefix="bramble-ext4-")
    rng = random.Random(4)
    try:
        main_img, files, part_len = main_image(tmp, rng)
        journal = journal_image(tmp)
        old = old_image(tmp)
        ro = ro_image(tmp)
        ro_before = open(ro, "rb").read()
        drives = []
        for name, path, port in (("m", main_img, "3"), ("j", journal, "4"), ("o", old, "1.2"), ("r", ro, "1.3")):
            drives += ["-drive", f"if=none,id={name},format=raw,file={path}", "-device", f"usb-storage,drive={name},id={name},bus=usb-bus.0,port={port}"]
        g = Guest(qemu + drives)
        try:
            for vol in ("MAIN", "JOURNAL", "OLD", "RO"):
                g.expect(f"on /Volumes/{vol}", f"{vol} was not mounted at boot", 60)
            if b"mounted read-only because it uses quotas" not in g.out:
                g.fail("the quota volume was not mounted read-only with a reason")
            g.login()
            guest_main(g, files)
            guest_others(g)
            g.check("umount /Volumes/OLD && test -e /Volumes/OLD || echo ejected", ["mount: OLD ejected; it is safe to remove", "ejected"], "ejecting OLD")
            clean(old, "OLD after eject, with the guest still running")
            g.finish()
        finally:
            g.close()
        part = os.path.join(tmp, "main-check.img")
        with open(main_img, "rb") as f:
            f.seek(START * 512)
            write(part, f.read(part_len))
        clean(part, "MAIN after poweroff")
        clean(journal, "JOURNAL after poweroff")
        clean(old, "OLD after poweroff")
        if open(ro, "rb").read() != ro_before:
            fail("the read-only volume changed")
        dump = os.path.join(tmp, "dump")
        os.makedirs(dump)
        sh("debugfs", "-R", f"rdump / {dump}", part)
        root = dump
        def got(p):
            return open(os.path.join(root, p), "rb").read()
        if got("copy.bin") != files["big.bin"] or got("copy-hard") != files["big.bin"]:
            fail("debugfs does not see copy.bin")
        if got("many/a/b/c/moved.txt") != b"hello ext4\nmore\n":
            fail("debugfs does not see the moved file")
        if got("small/s5.bin") != files["small/s4.bin"] or os.path.exists(os.path.join(root, "small/s4.bin")) or os.path.exists(os.path.join(root, "small/s3.bin")):
            fail("debugfs does not see the renames and removals")
        if os.path.exists(os.path.join(root, "deep")) or os.path.exists(os.path.join(root, "many/e00010")) or not os.path.exists(os.path.join(root, "many/fresh")):
            fail("debugfs does not see the folder changes")
        if os.readlink(os.path.join(root, "small/to-copy")) != "../copy.bin" or os.readlink(os.path.join(root, "slow2")) != "long/" * 30 + "end":
            fail("debugfs does not see the new symlinks")
        if got("seq.txt") != "".join(f"{i}\n" for i in range(1, 30001)).encode():
            fail("debugfs does not see seq.txt")
        if got("names2/日本語.txt") != "日本語\n".encode():
            fail("debugfs does not see the copied folder")
        st = " ".join(sh("debugfs", "-R", "stat /copy.bin", part).split())
        if "Mode: 0600" not in st or "Links: 2" not in st:
            fail(f"debugfs stat of copy.bin: {st[:300]}")
        extents = [l for l in sh("debugfs", "-R", "ex /copy.bin", part).splitlines() if l.strip()[:1].isdigit()]
        if len(extents) < 50:
            fail(f"copy.bin has only {len(extents)} extent lines; the free space was not fragmented")
        if sh("debugfs", "-R", "cat /after.txt", journal).count("after replay") != 1:
            fail("debugfs does not see the file written after the replay")
        jd = os.path.join(tmp, "a.txt")
        sh("debugfs", "-R", f"dump /a.txt {jd}", journal)
        if open(jd, "rb").read() != b"N" * 4096:
            fail("the replayed block is not on the disk")
        od = os.path.join(tmp, "renamed.txt")
        sh("debugfs", "-R", f"dump /renamed.txt {od}", old)
        if open(od, "rb").read() != b"changed\n":
            fail("debugfs does not see the ext2 change")
    except AssertionError as e:
        print(f"\nFAIL: {e}")
        return 1
    finally:
        shutil.rmtree(tmp, ignore_errors=True)
    print()
    print(f"PASS: ext4 (one with a dirty journal replayed at mount) and ext2 on USB sticks: mkfs files, fast and slow symlinks, hard links, indexed folders, writes, appends, a {len(extents)}-extent copy, renames, rm -r, chmod, eject, read-only quota volume; e2fsck -fn clean and debugfs sees every change")
    return 0


if __name__ == "__main__":
    sys.exit(main())
