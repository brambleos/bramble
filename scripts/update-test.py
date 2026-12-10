#!/usr/bin/env python3
import importlib.util
import os
import shutil
import struct
import subprocess
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
START = 2048
SECTORS = 522240
BOARD = "pi3"
DHCP = "dhcp: eth0 received an acknowledgement"
OWN = {"config.txt", "tryboot.txt", "bramble-update.txt"} | {f"bramble-{BOARD}-{s}.{e}" for s in "ab" for e in ("img", "cpio")}
JUNK = (".fseventsd", ".Spotlight-V100", ".Trashes", ".TemporaryItems", ".DS_Store")


def load(name, file):
    spec = importlib.util.spec_from_file_location(name, os.path.join(HERE, file))
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


net = load("nettest", "net-test.py")
repo = load("pkgrepo", "pkgrepo.py")


def fail(why):
    print(f"\nFAIL: {why}")
    raise SystemExit(1)


def py(*args):
    done = subprocess.run([sys.executable, "-I", *args], capture_output=True, text=True)
    if done.returncode != 0:
        fail(f"{' '.join(args)}: {done.stdout}{done.stderr}")
    return done.stdout


class Card:
    def __init__(self, tmp, files):
        self.tmp = tmp
        part = os.path.join(tmp, "part.img")
        with open(part, "wb") as f:
            f.truncate(SECTORS * 512)
        subprocess.run(["newfs_msdos", "-F", "32", "-v", "BOOT", "-S", "512", "-s", str(SECTORS), part], check=True, capture_output=True)
        mnt = os.path.join(tmp, "seed")
        os.makedirs(mnt, exist_ok=True)
        subprocess.run(["hdiutil", "attach", "-nobrowse", "-mountpoint", mnt, part], check=True, capture_output=True)
        try:
            for name, data in files.items():
                path = os.path.join(mnt, name)
                os.makedirs(os.path.dirname(path), exist_ok=True)
                open(path, "wb").write(data)
        finally:
            subprocess.run(["hdiutil", "detach", mnt], check=True, capture_output=True)
        self.path = os.path.join(tmp, "sd.img")
        mbr = bytearray(512)
        mbr[446:462] = bytes([0, 0, 0, 0, 0x0C, 0, 0, 0]) + struct.pack("<II", START, SECTORS)
        mbr[510:512] = b"\x55\xaa"
        with open(self.path, "wb") as f:
            f.write(mbr)
            f.write(bytes((START - 1) * 512))
            f.write(open(part, "rb").read())
            f.truncate(256 << 20)
        os.remove(part)

    def read(self):
        part = os.path.join(self.tmp, "check.img")
        with open(self.path, "rb") as f:
            f.seek(START * 512)
            open(part, "wb").write(f.read(SECTORS * 512))
        fsck = subprocess.run(["fsck_msdos", "-n", part], capture_output=True, text=True)
        if fsck.returncode != 0:
            fail("fsck_msdos found problems on the card:\n" + fsck.stdout + fsck.stderr)
        mnt = os.path.join(self.tmp, "mnt")
        os.makedirs(mnt, exist_ok=True)
        subprocess.run(["hdiutil", "attach", "-readonly", "-nobrowse", "-mountpoint", mnt, part], check=True, capture_output=True)
        files = {}
        try:
            for here, dirs, names in os.walk(mnt):
                dirs[:] = [d for d in dirs if d not in JUNK]
                for n in names:
                    if n in JUNK or n.startswith("._"):
                        continue
                    full = os.path.join(here, n)
                    files[os.path.relpath(full, mnt)] = open(full, "rb").read()
        finally:
            subprocess.run(["hdiutil", "detach", mnt], capture_output=True)
        os.remove(part)
        return files


def firmware(cfg, board=BOARD):
    applies, kernel, initrd = True, None, None
    for raw in cfg.decode().splitlines():
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        if line.startswith("["):
            applies = line[1:].split("]")[0].strip().lower() in ("all", board)
            continue
        if not applies:
            continue
        if line.startswith("kernel="):
            kernel = line.split("=", 1)[1].strip()
        elif line.split()[0] == "initramfs":
            words = line.split()
            initrd = (words[1], int(words[2], 16))
    return kernel, initrd


class Guest(net.Guest):
    def login(self):
        if not self.pump(DHCP, 60):
            self.fail("no DHCP lease at boot")
        if not self.pump("bramble login: ", 30):
            self.fail("kernel did not reach the login prompt")
        time.sleep(0.3)
        self.write("root\r")
        if not self.pump("Password: ", 10):
            self.fail("no password prompt")
        self.write("root\r")
        if not self.pump("root@bramble:~# ", 10):
            self.fail("root could not log in over the serial line")

    def restarted(self, why):
        if not self.pump("input test: restarting", 30):
            self.fail(why)
        self.proc.wait(timeout=20)
        self.pump(None, 1)


def main():
    kernel_path, qemu = os.path.abspath(sys.argv[1]), sys.argv[2:]
    work = tempfile.mkdtemp(prefix="bramble-update-")
    www = os.path.join(work, "www")
    os.makedirs(www)
    key = os.path.join(work, "test.key")
    py(os.path.join(HERE, "pkgrepo.py"), "keygen", key)
    public = repo.public_key(repo.read_key(key)).hex()
    empty = os.path.join(work, "recipes")
    open(empty, "w").close()
    py(os.path.join(HERE, "pkgrepo.py"), "build", empty, www, key, "1")

    kernel = open(kernel_path, "rb").read()
    docs = os.path.join(work, "docs")
    os.makedirs(docs)
    open(os.path.join(docs, "release-note.txt"), "w").write("built for the update test\n")
    factory_cpio = os.path.join(work, "factory.cpio")
    py(os.path.join(HERE, "mkcpio.py"), factory_cpio, f"docs={docs}")
    broken = os.path.join(work, "broken.img")
    open(broken, "wb").write(os.urandom(64 << 10))

    def publish(version, serial, k):
        py(os.path.join(HERE, "sysrelease.py"), "build", www, key, version, str(serial), f"{BOARD}={k},{factory_cpio}", "--notes", f"Update test {version}")

    original = open(os.path.join(HERE, "..", "boot", "config.txt"), "rb").read()
    mine = {
        "bramble-pi3.img": kernel,
        "bramble-pi4.img": os.urandom(5000),
        "bramble-pi5.img": os.urandom(6000),
        "bramble-firmware.cpio": open(factory_cpio, "rb").read(),
        "bootcode.bin": os.urandom(3000),
        "start.elf": os.urandom(4000),
        "fixup.dat": os.urandom(700),
        "My Notes.txt": b"personal notes at the top of the card\n",
        "bramble/mine/photo.jpg": os.urandom(20000),
    }
    card = Card(work, dict(mine, **{"config.txt": original}))
    httpd = net.serve(www)
    url = f"http://10.0.2.2:{httpd.server_address[1]}/"
    tryboot = [False]
    boots = [0]

    def check(files, what):
        for name, data in mine.items():
            if files.get(name) != data:
                fail(f"{what}: {name} was changed")
        for name in files:
            if name in mine or name in OWN or name.startswith("bramble/"):
                continue
            fail(f"{what}: unexpected {name} on the card")
        print(f"ok: {what}: personal files, firmware and factory files untouched, fsck clean")

    def boot():
        boots[0] += 1
        files = card.read()
        cfg = files.get("tryboot.txt") if tryboot[0] else None
        if tryboot[0] and cfg is None:
            print("firmware: tryboot flag set but no tryboot.txt; using config.txt")
        if cfg is None:
            cfg = files["config.txt"]
        used = "tryboot.txt" if tryboot[0] and "tryboot.txt" in files else "config.txt"
        tryboot[0] = False
        kname, (iname, addr) = firmware(cfg)
        print(f"\n=== boot {boots[0]}: firmware (simulated) reads {used}: kernel={kname} initramfs {iname} {addr:#x}")
        kfile, ifile = os.path.join(work, f"boot-{boots[0]}.img"), os.path.join(work, f"boot-{boots[0]}.cpio")
        open(kfile, "wb").write(files[kname])
        open(ifile, "wb").write(files[iname])
        return Guest(qemu + ["-kernel", kfile, "-device", f"loader,file={ifile},addr={addr:#x},force-raw=on", "-drive", f"if=sd,format=raw,file={card.path}"])

    def restart(g, why):
        out = g.out.decode(errors="replace")
        g.restarted(why)
        tryboot[0] = "update: tryboot flag set (simulated" in g.out.decode(errors="replace")
        return out

    try:
        g = boot()
        try:
            g.login()
            g.run(f"pkg repo {url} {public}", "Repository set.", "pkg repo did not save the repository")
            g.run("softwareupdate --status", "slot\tfactory", "the factory card was not recognised")
            g.run("softwareupdate -l", "the repository has no system releases for pi3", "a missing system index was not reported", 40)
            publish("0.8.0", 100, kernel_path)
            index = os.path.join(www, "system", BOARD, "index")
            good = open(index, "rb").read()
            open(index, "wb").write(good.replace(b"Update test", b"Evil test"))
            g.run("softwareupdate -i; echo st=$?", "signature does not match the repository key", "a changed system index was accepted", 40)
            open(index, "wb").write(good)
            pool = os.path.join(www, "system", BOARD, "0.8.0", f"bramble-{BOARD}.img")
            data = open(pool, "rb").read()
            open(pool, "wb").write(data[:-1] + bytes([data[-1] ^ 1]))
            g.run("softwareupdate -i; echo st=$?", "does not match the signed checksum; nothing was changed", "a tampered kernel was accepted", 90)
            g.finish()
        finally:
            g.close()
        files = card.read()
        if files["config.txt"] != original:
            fail("config.txt changed after a refused update")
        for name in OWN - {"config.txt"}:
            if name in files or name + ".part" in files:
                fail(f"{name} was left on the card after a refused update")
        check(files, "after the refused updates")
        open(pool, "wb").write(data)

        g = boot()
        try:
            g.login()
            g.run(f"pkg repo {url} {public}", "Repository set.", "pkg repo did not save the repository")
            g.run("softwareupdate -l", "Bramble 0.8.0 for pi3", "softwareupdate -l did not find the release", 40)
            g.run("softwareupdate -l", "Packages are up to date.", "softwareupdate -l did not check the packages", 40)
            g.run("softwareupdate -i", "Bramble 0.8.0 is ready.", "softwareupdate -i did not install the release", 90)
            g.run("softwareupdate --status", "phase\tready", "the update was not recorded as ready")
            g.write("softwareupdate --restart\r")
            if not g.pump("update: tryboot flag set (simulated", 30):
                g.fail("softwareupdate --restart did not set the tryboot flag")
            restart(g, "softwareupdate --restart did not restart")
        finally:
            g.close()
        files = card.read()
        if files["config.txt"] != original:
            fail("config.txt changed before the new system was tried")
        for role, ext in (("kernel", "img"), ("initramfs", "cpio")):
            want = open(os.path.join(www, "system", BOARD, "0.8.0", f"bramble-{BOARD}.{ext}"), "rb").read()
            if files.get(f"bramble-{BOARD}-a.{ext}") != want:
                fail(f"the {role} in slot a is not the published one")
        if firmware(files["tryboot.txt"]) != (f"bramble-{BOARD}-a.img", (f"bramble-{BOARD}-a.cpio", 0x20000000)):
            fail("tryboot.txt does not start slot a")
        for other in ("pi4", "pi5"):
            if firmware(files["tryboot.txt"], other) != firmware(original, other):
                fail(f"tryboot.txt changes what {other} starts")
        if b"phase trying" not in files["bramble-update.txt"]:
            fail("the state file does not say the update is being tried")
        check(files, "after installing 0.8.0")
        if not tryboot[0]:
            fail("the restart did not ask for tryboot")

        g = boot()
        try:
            if not g.pump("update: trying Bramble 0.8.0 from slot a", 60):
                g.fail("the trial boot was not noticed")
            g.login()
            if not g.pump("update: Bramble 0.8.0 is now the system on this card", 45):
                g.fail("the healthy trial was not kept")
            g.run("softwareupdate --status", "phase\tcommitted", "the commit was not recorded")
            g.run("softwareupdate --status", "running\t0.8.0", "the running release is not 0.8.0")
            g.run(f"pkg repo {url} {public}", "Repository set.", "pkg repo did not save the repository")
            shutil.copy(index, index + ".100")
            shutil.copy(index + ".sig", index + ".sig.100")
            publish("0.9.0", 200, broken)
            g.write("softwareupdate -i --restart\r")
            if not g.pump("Bramble 0.9.0 is ready.", 90):
                g.fail("softwareupdate -i did not install 0.9.0")
            restart(g, "softwareupdate -i --restart did not restart")
        finally:
            g.close()
        files = card.read()
        if firmware(files["config.txt"]) != (f"bramble-{BOARD}-a.img", (f"bramble-{BOARD}-a.cpio", 0x20000000)):
            fail("config.txt was not pointed at slot a after the healthy start")
        for other in ("pi4", "pi5"):
            if firmware(files["config.txt"], other) != firmware(original, other):
                fail(f"committing pi3 changed what {other} starts")
        if firmware(files["tryboot.txt"]) != (f"bramble-{BOARD}-b.img", (f"bramble-{BOARD}-b.cpio", 0x20000000)):
            fail("tryboot.txt does not start slot b")
        if files.get(f"bramble-{BOARD}-b.img") != open(broken, "rb").read():
            fail("slot b does not hold the 0.9.0 kernel")
        state = files["bramble-update.txt"].decode()
        if "phase trying" not in state or "version 0.9.0" not in state or "seen 200" not in state:
            fail(f"the state file is wrong:\n{state}")
        check(files, "after committing 0.8.0 and installing 0.9.0")
        if not tryboot[0]:
            fail("the second restart did not ask for tryboot")

        g = boot()
        try:
            if g.pump("bramble login: ", 12):
                g.fail("the broken kernel started")
            print("\nfirmware (simulated): the trial kernel never started; power cycling, which clears the one-shot tryboot flag")
        finally:
            g.close()

        g = boot()
        try:
            if not g.pump("update: Bramble 0.9.0 did not start, so this card went back to 0.8.0", 60):
                g.fail("the fallback was not recorded")
            g.login()
            g.run("softwareupdate --status", "phase\tfailed", "the failed update was not recorded")
            g.run("softwareupdate --status", "running\t0.8.0", "the fallback is not running 0.8.0")
            g.run(f"pkg repo {url} {public}", "Repository set.", "pkg repo did not save the repository")
            os.replace(index + ".100", index)
            os.replace(index + ".sig.100", index + ".sig")
            g.run("softwareupdate -l; echo st=$?", "older system index (serial 100)", "an older system index was accepted", 40)
            g.finish()
        finally:
            g.close()
        files = card.read()
        if "tryboot.txt" in files:
            fail("tryboot.txt was left after the fallback")
        if firmware(files["config.txt"]) != (f"bramble-{BOARD}-a.img", (f"bramble-{BOARD}-a.cpio", 0x20000000)):
            fail("config.txt moved during the fallback")
        if "phase failed" not in files["bramble-update.txt"].decode():
            fail("the state file does not record the failure")
        check(files, "after the fallback")
    finally:
        httpd.shutdown()
        shutil.rmtree(work, ignore_errors=True)
    print("\nPASS: signed system index and files, refused a changed index and a tampered kernel with the card unchanged, installed 0.8.0 into slot a, "
          "tried it with (simulated) tryboot, kept it after a healthy start, installed a broken 0.9.0 into slot b, fell back to 0.8.0 after a power cycle, "
          "refused an older index; personal, firmware and factory files untouched, fsck clean after every boot. "
          "The firmware's tryboot was simulated by this script: QEMU has no Raspberry Pi firmware.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
