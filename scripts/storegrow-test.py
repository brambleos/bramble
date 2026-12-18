#!/usr/bin/env python3
import importlib.util
import os
import re
import select
import shutil
import subprocess
import sys
import tempfile
import time

here = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("sim", os.path.join(here, "sim.py"))
sim = importlib.util.module_from_spec(spec)
spec.loader.exec_module(sim)

MIB = 1 << 20
SMALL = 256 << 20
PROMPT = b"root@bramble:~# "
# isa-debug-exit remaps: QEMU exits 4 * code + 3, so a power cut that the Pi
# semihosting path reports as 7 leaves the x86 run at 31.
CUT = int(os.environ.get("BRAMBLE_CUT", "7"))
ISA_EXIT = int(os.environ.get("BRAMBLE_ISA_EXIT", "0"))
# One factor for every budget (scripts/wyse-run.py passes it on the emulated
# x86; the Pi leaves it at 1).
SLOW = int(os.environ.get("BRAMBLE_SLOW", "1"))
TIMEOUT = 2400 * SLOW
FILES = ["/root/tree/deep/er/a.bin", "/root/tree/b.bin", "/root/tree/note.txt", "/home/bob/work/w.txt"]
META = ["/root/tree", "/root/tree/deep", "/root/tree/deep/er", "/root/tree/deep/er/a.bin", "/root/tree/b.bin", "/root/tree/note.txt", "/root/tree/link", "/home/bob", "/home/bob/work", "/home/bob/work/t.txt", "/home/bob/work/w.txt"]


def fail(why):
    print(f"\nFAIL: {why}", flush=True)
    raise SystemExit(1)


class Guest:
    def __init__(self, qemu, card, extra=()):
        if os.environ.get("BRAMBLE_SDHCI"):
            # The Pi's machine has an SD host on the SoC and takes if=sd; q35
            # needs the controller spelled out as sdhci-pci with a card on it.
            cmd = qemu + ["-drive", f"if=none,format=raw,id=sd0,file={card}",
                          "-device", "sdhci-pci", "-device", "sd-card,drive=sd0", *extra]
        else:
            cmd = qemu + ["-drive", f"if=sd,format=raw,file={card}", *extra]
        self.deadline = time.time() + TIMEOUT
        self.proc = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        self.out = b""

    def read(self, seconds):
        r, _, _ = select.select([self.proc.stdout], [], [], seconds)
        if not r:
            return True
        chunk = os.read(self.proc.stdout.fileno(), 65536)
        if not chunk:
            return False
        self.out += chunk
        sys.stdout.write(chunk.decode(errors="replace"))
        sys.stdout.flush()
        return True

    def wait(self, pattern, seconds, since=0):
        end = time.time() + seconds
        rx = re.compile(pattern)
        while True:
            m = rx.search(self.out, since)
            if m or time.time() >= end or not self.read(0.05):
                return m

    def expect(self, pattern, why, seconds=120, since=0):
        seconds = seconds * SLOW
        m = self.wait(pattern, seconds, since)
        if not m:
            self.close()
            fail(why)
        return m

    def send(self, text):
        self.proc.stdin.write(text.encode())
        self.proc.stdin.flush()

    def login(self):
        self.expect(rb"bramble login: ", "no login prompt")
        time.sleep(0.3)
        self.send("root\r")
        self.expect(rb"Password: ", "no password prompt", 20)
        self.send("root\r")
        self.expect(re.escape(PROMPT), "root could not log in", 20)
        self.wait(rb"bluetooth: no controller[^\n]*\n", 15)

    def run(self, command, seconds=120):
        seconds *= SLOW
        start = len(self.out)
        self.send(command + "; echo end $?\r")
        m = self.wait(rb"\r\nend (\d+)\r\n", seconds, start)
        if not m:
            self.close()
            fail(f"'{command}' did not finish within {seconds} s")
        echo = self.out.find(b"end $?", start)
        begin = self.out.find(b"\n", echo) if echo >= 0 else start
        text = re.sub(rb"(?:bluetooth|hdmi|vchiq|sound): [^\r\n]*\r?\n", b"", self.out[begin:m.start()])
        return text.decode(errors="replace"), int(m.group(1))

    def ok(self, command, expect=(), seconds=120):
        seconds *= SLOW
        text, status = self.run(command, seconds)
        if status != 0 or any(e not in text for e in expect):
            self.close()
            fail(f"'{command}' ended with {status}: {text[-800:]!r}")
        return text

    def off(self):
        start = len(self.out)
        self.send("poweroff\r")
        self.expect(rb"input test: done", "poweroff did not finish", 60, start)
        try:
            self.proc.wait(timeout=60)
        except subprocess.TimeoutExpired:
            self.close()
            fail("QEMU did not exit after poweroff")
        while self.read(0.05) and self.proc.poll() is None:
            pass
        if self.proc.returncode != ISA_EXIT:
            fail(f"the kernel exited with {self.proc.returncode}, expected {ISA_EXIT}, after poweroff")

    def close(self):
        if self.proc.poll() is None:
            self.proc.kill()
            self.proc.wait()


def store(tmp, card):
    r = subprocess.run([os.environ["FS_HOST"], tmp, "store", "--only", card], capture_output=True, text=True)
    if r.returncode != 0:
        fail(f"the store on {os.path.basename(card)} failed its check:\n{r.stdout}{r.stderr}")
    head, *lines = r.stdout.strip().splitlines()
    m = re.search(r"store ok: (\d+) MB in (\d+) pieces, (\d+) blocks; (.*)", head)
    if not m:
        fail(f"unexpected store check output: {head!r}")
    listing = {}
    for line in lines:
        parts = line.split(None, 3)
        if len(parts) == 4:
            listing[parts[3]] = (parts[0], parts[1], int(parts[2]))
    return int(m.group(1)), int(m.group(3)), m.group(4), listing


def fsck(tmp, card):
    part = os.path.join(tmp, "fat.img")
    zero = bytes(MIB)
    with open(card, "rb") as src, open(part, "wb") as dst:
        src.seek(sim.START * 512)
        while chunk := src.read(MIB):
            if chunk == zero[:len(chunk)]:
                dst.seek(len(chunk), 1)
            else:
                dst.write(chunk)
        dst.truncate(os.path.getsize(card) - sim.START * 512)
    r = subprocess.run(["fsck_msdos", "-n", part], capture_output=True, text=True)
    os.remove(part)
    if r.returncode != 0 or "?" in r.stdout:
        fail(f"fsck_msdos found problems on {os.path.basename(card)}:\n{r.stdout}{r.stderr}")


def unclean(card):
    with open(card, "rb") as f:
        f.seek(sim.START * 512)
        bpb = f.read(512)
        bps, reserved = int.from_bytes(bpb[11:13], "little"), int.from_bytes(bpb[14:16], "little")
        f.seek(sim.START * 512 + reserved * bps + 4)
        return int.from_bytes(f.read(4), "little") & 0x0800_0000 == 0


def same_meta(before, after, why):
    for path in META:
        if path not in before:
            fail(f"{path} was not in the store before the grow")
        if after.get(path) != before[path]:
            fail(f"{why}: {path} is {after.get(path)}, was {before[path]}")


def sums(g):
    text = g.ok("sha512sum " + " ".join(FILES))
    found = dict((p, s) for s, p in re.findall(r"([0-9a-f]{128})\s+(\S+)", text))
    if sorted(found) != sorted(FILES):
        g.close()
        fail(f"sha512sum did not list every file: {text!r}")
    return found


def store_row(g):
    text = g.ok("df -k")
    rows = [line.split() for line in text.splitlines() if line.startswith("mmc0") and line.split()[-1] == "/"]
    if len(rows) != 1:
        g.close()
        fail(f"df -k shows no single card store on /: {text!r}")
    return int(rows[0][1]) * 1024


def boot_cut(qemu, card, k):
    g = Guest(qemu, card, ["-append", f"storegrow.cut={k}"])
    g.expect(rb"mount: mmc0: making|block: power cut at write \d+", "the cut boot did not reach the grow", 180)
    if b"block: power cut" not in g.out:
        g.close()
        fail("the store was remade instead of grown")
    try:
        g.proc.wait(timeout=30)
    except subprocess.TimeoutExpired:
        g.close()
        fail(f"QEMU did not stop at write {k}")
    while g.read(0.05) and g.proc.poll() is None:
        pass
    if g.proc.returncode != CUT or f"block: power cut at write {k} ".encode() not in g.out:
        fail(f"the power cut at write {k} did not happen (exit {g.proc.returncode})")


def main():
    initrd_cpio, initrd, qemu = sys.argv[1], sys.argv[2], sys.argv[3:]
    if initrd != "stick":  # scripts/wyse-run.py carries the cpio on the boot stick
        qemu = qemu + ["-device", f"loader,file={initrd_cpio},addr={initrd},force-raw=on"]
    tmp = tempfile.mkdtemp(prefix="bramble-storegrow-")
    results = []
    try:
        card = os.path.join(tmp, "sd.img")
        sim.fat_image(card, "BRAMBLESIM", SMALL // 512 - sim.START, lambda mnt: os.makedirs(os.path.join(mnt, "bramble", "home")))

        g = Guest(qemu, card)
        made = g.expect(rb"mount: mmc0: making bramble/system.bfs \(([\d.]+ [KMG]B)\)", "the 256 MB card did not get a store", 180)
        old_text = made.group(1).decode()
        g.login()
        for d in ["/root/tree", "/root/tree/deep", "/root/tree/deep/er"]:
            g.ok(f"mkdir {d}")
        g.ok("cgrow write /root/tree/deep/er/a.bin 3 11", ["wrote"])
        g.ok("cgrow write /root/tree/b.bin 2 12", ["wrote"])
        g.ok("echo kept across the grow > /root/tree/note.txt")
        g.ok("ln -s deep/er/a.bin /root/tree/link")
        g.ok("chmod 750 /root/tree/deep")
        g.ok("chmod 711 /root/tree/deep/er")
        g.ok("chmod 600 /root/tree/b.bin")
        g.ok("chmod 640 /root/tree/note.txt")
        g.ok("printf 'grow-pw-1\\ngrow-pw-1\\n' | adduser bob", ["added bob"])
        g.ok("sudo -u bob mkdir /home/bob/work")
        g.ok("sudo -u bob touch /home/bob/work/t.txt")
        g.ok("echo from root > /home/bob/work/w.txt")
        g.ok("chmod 604 /home/bob/work/w.txt")
        before = sums(g)
        g.ok("sync")
        g.off()
        old_mb, old_blocks, check, listing = store(tmp, card)
        uids = {listing.get(p, ("", "", 0))[1] for p in META}
        if len(uids) < 2:
            fail(f"the tree has only the owners {uids}")
        print(f"\n[the 256 MB card: store {old_mb} MB, {old_blocks} blocks; {check}]", flush=True)
        results.append(f"a 256 MB card made a {old_text} store; files, a symlink, modes 750/711/600/640/604 and two owners written")

        g = Guest(qemu, card)
        g.expect(rb"keeps every folder on the card: store ([\d.]+ [KMG]B)", "the full 256 MB card did not mount its store", 180)
        if b"grew from" in g.out:
            g.close()
            fail("the store grew on a card with no spare room")
        g.login()
        g.off()
        mb, blocks, _, again = store(tmp, card)
        if (mb, blocks) != (old_mb, old_blocks):
            fail(f"the store changed on a card with no spare room: {mb} MB, {blocks} blocks")
        same_meta(listing, again, "after a boot with no spare room")
        results.append("a second boot on the full card left the store as it was")

        sim.grow(card)
        if os.path.getsize(card) != sim.SIZE:
            fail("sim.grow did not make a 4 GB card")
        base = os.path.join(tmp, "base.img")
        subprocess.run(["cp", "-c", card, base], check=True)

        g = Guest(qemu, card)
        m = g.expect(rb"mount: mmc0: bramble/system.bfs grew from ([\d.]+ [KMG]B) to ([\d.]+ [KMG]B)", "the store did not grow on the 4 GB card", 300)
        grew = (m.group(1).decode(), m.group(2).decode())
        if grew[0] != old_text:
            g.close()
            fail(f"the grow line says it grew from {grew[0]}, but the store was {old_text}")
        writes = int(g.expect(rb"storegrow: the grow took (\d+) writes", "the test kernel did not count the grow's writes", 30).group(1))
        g.expect(rb"keeps every folder on the card: store " + re.escape(m.group(2)), "the mount summary does not show the grown store", 60)
        g.login()
        size = store_row(g)
        if size < 1500 * MIB:
            g.close()
            fail(f"df shows the grown store as {size} bytes")
        if sums(g) != before:
            g.close()
            fail("a file changed when the store grew")
        t = time.time()
        wrote = g.ok("cgrow write /root/big.bin 300 99", ["wrote"], 600)
        took_w = time.time() - t
        t = time.time()
        read = g.ok("cgrow sum /root/big.bin 300 99", ["same"], 600)
        took_r = time.time() - t
        ws, rs = re.search(r"sum ([0-9a-f]{16})", wrote).group(1), re.search(r"sum ([0-9a-f]{16})", read).group(1)
        if ws != rs:
            g.close()
            fail(f"the 300 MiB file read back with sum {rs}, written with {ws}")
        after_df = store_row(g)
        g.off()
        mb, blocks, check, grown = store(tmp, card)
        if blocks * 4096 < size or mb * MIB < size:
            fail(f"the store file is {mb} MB with {blocks} blocks, df said {size}")
        same_meta(listing, grown, "after the grow")
        if grown.get("/root/big.bin", (0, 0, 0))[2] != 300 * MIB:
            fail("the 300 MiB file is not in the grown store")
        fsck(tmp, card)
        print(f"\n[grown store: {mb} MB, {blocks} blocks; {check}]", flush=True)
        results.append(f"after sim.grow to 4 GB the store grew from {grew[0]} to {grew[1]} in {writes} writes; df showed {size >> 20} MiB; every file, mode and owner kept")
        results.append(f"a 300 MiB file written in {took_w:.0f} s and read back in {took_r:.0f} s with the same checksum ({after_df >> 20} MiB store); the checker and fsck_msdos were clean")

        grown_blocks = blocks
        kept_old = 0
        left_unclean = 0
        points = sorted({1, 2, writes // 3, 2 * writes // 3, writes - 17, writes - 8, writes - 1, writes} & set(range(1, writes + 1)))
        for k in points:
            cut = os.path.join(tmp, "cut.img")
            if os.path.exists(cut):
                os.remove(cut)
            subprocess.run(["cp", "-c", base, cut], check=True)
            boot_cut(qemu, cut, k)
            dirty = unclean(cut)
            left_unclean += dirty
            mb, blocks, _, now = store(tmp, cut)
            if blocks not in (old_blocks, grown_blocks):
                fail(f"after the cut at write {k} the store has {blocks} blocks, neither {old_blocks} nor {grown_blocks}")
            kept_old += blocks == old_blocks
            same_meta(listing, now, f"after the cut at write {k}")
            g = Guest(qemu, cut)
            m = g.expect(rb"mount: mmc0: bramble/system.bfs grew from ([\d.]+ [KMG]B) to ([\d.]+ [KMG]B)", f"the boot after the cut at write {k} did not grow the store", 300)
            g.login()
            if dirty:
                g.expect(rb"vfs: background checks finished", f"the FAT check after the cut at write {k} did not finish", 300)
            if sums(g) != before:
                g.close()
                fail(f"a file changed after the cut at write {k}")
            if store_row(g) < 1500 * MIB:
                g.close()
                fail(f"df does not show the grown store after the cut at write {k}")
            g.off()
            _, blocks2, _, now = store(tmp, cut)
            same_meta(listing, now, f"after the boot that followed the cut at write {k}")
            fsck(tmp, cut)
            print(f"\n[cut at write {k} of {writes}: the store mounted at {blocks} blocks with every file{', the card was left not safely removed' if dirty else ''}, then grew to {m.group(2).decode()} ({blocks2} blocks)]", flush=True)
            os.remove(cut)
        results.append(f"power cuts at writes {', '.join(map(str, points))} of {writes} left a store that mounted with every file and checked clean ({kept_old} at the old size, {left_unclean} left the card not safely removed); the next boot checked the FAT in the background, grew the store, and fsck_msdos was clean")
    finally:
        shutil.rmtree(tmp, ignore_errors=True)
    print("\nstoregrow: " + "; ".join(results))
    print("\nPASS: the card store grows to use a bigger card, survives power cuts during the grow and stays put when there is no room")
    return 0


if __name__ == "__main__":
    sys.exit(main())
