#!/usr/bin/env python3
import os
import re
import select
import shutil
import socket
import struct
import subprocess
import sys
import tempfile
import time

WIDTH, HEIGHT = 1280, 720
START = 2048
SECTORS = 522240
NAMES = {" ": "spc", "-": "minus", ".": "dot", "\n": "ret", "\t": "tab", ">": "shift-dot", "/": "slash", ";": "semicolon"}


def card(tmp):
    part = os.path.join(tmp, "part.img")
    with open(part, "wb") as f:
        f.truncate(SECTORS * 512)
    subprocess.run(["newfs_msdos", "-F", "32", "-v", "BOOTFS", "-S", "512", "-s", str(SECTORS), part], check=True, capture_output=True)
    mnt = os.path.join(tmp, "seed")
    os.makedirs(mnt, exist_ok=True)
    subprocess.run(["hdiutil", "attach", "-nobrowse", "-mountpoint", mnt, part], check=True, capture_output=True)
    try:
        os.makedirs(os.path.join(mnt, "bramble", "home", "root", "Notes"))
        open(os.path.join(mnt, "bramble", "home", "root", "Notes", "old.txt"), "w").write("from the fat home\n")
    finally:
        subprocess.run(["hdiutil", "detach", mnt], check=True, capture_output=True)
    path = os.path.join(tmp, "sd.img")
    mbr = bytearray(512)
    mbr[446:462] = bytes([0, 0, 0, 0, 0x0C, 0, 0, 0]) + struct.pack("<II", START, SECTORS)
    mbr[510:512] = b"\x55\xaa"
    with open(path, "wb") as f:
        f.write(mbr)
        f.write(bytes((START - 1) * 512))
        f.write(open(part, "rb").read())
        f.truncate(256 << 20)
    os.remove(part)
    return path


def inspect(tmp, path):
    part = os.path.join(tmp, "check.img")
    with open(path, "rb") as f:
        f.seek(START * 512)
        open(part, "wb").write(f.read(SECTORS * 512))
    fsck = subprocess.run(["fsck_msdos", "-n", part], capture_output=True, text=True)
    if fsck.returncode != 0:
        raise AssertionError("fsck_msdos found problems:\n" + fsck.stdout + fsck.stderr)
    mnt = os.path.join(tmp, "mnt")
    os.makedirs(mnt, exist_ok=True)
    subprocess.run(["hdiutil", "attach", "-readonly", "-nobrowse", "-mountpoint", mnt, part], check=True, capture_output=True)
    try:
        old = open(os.path.join(mnt, "bramble", "home", "root", "Notes", "old.txt")).read()
        settings = open(os.path.join(mnt, "bramble", "settings.txt")).read()
        conf = os.path.join(mnt, "bramble", "network.conf")
        network = open(conf).read() if os.path.exists(conf) else ""
        store = os.path.getsize(os.path.join(mnt, "bramble", "system.bfs"))
    finally:
        subprocess.run(["hdiutil", "detach", mnt], capture_output=True)
    if old != "from the fat home\n":
        raise AssertionError("the original home folder on FAT was changed")
    check = subprocess.run([os.environ["FS_HOST"], tmp, "store", "--only", part], capture_output=True, text=True)
    os.remove(part)
    print(check.stdout)
    if check.returncode != 0:
        raise AssertionError("the store failed its check:\n" + check.stdout + check.stderr)
    return settings, store, check.stdout, network


class Guest:
    def __init__(self, qemu, tmp, sd):
        self.sock = os.path.join(tmp, "monitor")
        cmd = qemu + ["-drive", f"if=sd,format=raw,file={sd}", "-global", f"bcm2835-fb.xres={WIDTH}", "-global", f"bcm2835-fb.yres={HEIGHT}", "-monitor", f"unix:{self.sock},server,nowait"]
        self.proc = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        self.tmp = tmp
        self.out = b""
        self.mark = 0
        self.mon = None
        self.pos = (WIDTH // 2, HEIGHT // 2)

    def pump(self, until, seconds):
        end = time.time() + seconds
        while time.time() < end:
            if until is not None and until.encode() in self.out[self.mark:]:
                return True
            r, _, _ = select.select([self.proc.stdout], [], [], 0.05)
            if r:
                chunk = os.read(self.proc.stdout.fileno(), 65536)
                if not chunk:
                    break
                self.out += chunk
                sys.stdout.write(chunk.decode(errors="replace"))
                sys.stdout.flush()
        return until is None or until.encode() in self.out[self.mark:]

    def expect(self, text, why, seconds=60):
        if not self.pump(text, seconds):
            raise AssertionError(f"{why}: did not see {text!r}")
        self.mark = self.out.index(text.encode(), self.mark) + len(text)

    def send(self, line, wait=0.1):
        if self.mon is None:
            for _ in range(50):
                try:
                    self.mon = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
                    self.mon.connect(self.sock)
                    break
                except OSError:
                    time.sleep(0.1)
        self.mon.sendall(line.encode() + b"\n")
        self.pump(None, wait)

    def type(self, text):
        for c in text:
            self.send(f"sendkey {NAMES.get(c, c)}", 0.05)

    def click(self, x, y):
        self.send(f"mouse_move {x - self.pos[0]} {y - self.pos[1]}", 0.3)
        self.pos = (x, y)
        self.send("mouse_button 1", 0.1)
        self.send("mouse_button 0", 0.5)

    def serial(self, text):
        self.proc.stdin.write(text.encode())
        self.proc.stdin.flush()

    def shell(self):
        self.serial("root\n")
        self.pump(None, 0.5)
        self.serial("root\n")
        self.pump(None, 1.0)

    def pixel(self, x, y):
        path = os.path.join(self.tmp, "shot.ppm")
        if os.path.exists(path):
            os.remove(path)
        self.send(f"screendump {path}", 0.5)
        for _ in range(40):
            if os.path.exists(path) and os.path.getsize(path) >= WIDTH * HEIGHT * 3:
                break
            self.pump(None, 0.1)
        data = open(path, "rb").read()
        m = re.match(rb"P6\s+(\d+)\s+(\d+)\s+255\s", data)
        i = m.end() + (y * int(m[1]) + x) * 3
        return sum(data[i:i + 3]) / 3

    def close(self):
        self.proc.kill()
        self.proc.wait()


def login(g):
    g.expect("desktop: ", "the desktop did not start", 90)
    g.pump(None, 1.5)
    g.type("root\n")
    g.expect("desktop: root logged in", "login failed")
    g.expect("terminal: tab 1 opened", "no terminal window after login")
    g.pump(None, 1.0)


def main():
    qemu = sys.argv[1:]
    tmp = tempfile.mkdtemp(prefix="bramble-persist-")
    try:
        sd = card(tmp)
        g = Guest(qemu, tmp, sd)
        try:
            g.expect("copied 1 files from bramble/home into the store", "the old home folder was not copied into the store")
            g.expect("keeps every folder on the card", "the card store was not used")
            login(g)
            if g.pixel(450, 102) < 150:
                raise AssertionError("the first boot was not in light mode")
            g.type("echo hello card > note.txt\n")
            g.type("mkdir /projects\n")
            g.type("echo kept > /projects/a.txt\n")
            g.type("echo gone > /tmp/t.txt\n")
            g.pump(None, 1.0)
            dock = [int(v) for v in re.findall(rb"desktop: dock at ([\d ]+)", g.out)[-1].split()]
            g.click(dock[5], dock[-1])
            g.expect("desktop: System Settings opened", "System Settings did not open")
            g.expect("settings: panes at ", "System Settings did not draw its panes")
            g.pump(None, 0.8)
            fx, fy, fw, fh = [int(v) for v in re.findall(rb"desktop: System Settings opened window \d+ at (-?\d+) (-?\d+) (\d+)x(\d+)", g.out)[-1]]
            top = fy + fh - int(re.findall(rb"settings: content \d+x(\d+)", g.out)[-1])
            panes = [int(v) for v in re.findall(rb"settings: panes at ([\d ]+)", g.out)[-1].split()]
            g.click(fx + panes[0], top + panes[1 + 6])
            g.expect("settings: appearance tiles at ", "the Appearance pane did not draw")
            tiles = [int(v) for v in re.findall(rb"settings: appearance tiles at ([\d ]+)", g.out)[-1].split()]
            g.click(fx + tiles[2], top + tiles[3])
            g.pump(None, 0.8)
            g.click(fx + panes[0], top + panes[1 + 1])
            g.expect("settings: network wlan0 manual at ", "the Network pane did not show wlan0")
            nx, ny = [int(v) for v in re.findall(rb"settings: network wlan0 manual at (\d+) (\d+)", g.out)[-1]]
            g.click(fx + nx, top + ny)
            g.expect("settings: network form for wlan0", "Manually in the Network pane did not open the address form")
            g.pump(None, 0.5)
            g.type("192.168.1.50\t\t192.168.1.1\t1.1.1.1")
            g.pump(None, 0.5)
            if os.environ.get("BRAMBLE_SHOTS"):
                g.send(f"screendump {os.path.join(os.environ['BRAMBLE_SHOTS'], 'network-form.ppm')}", 0.6)
            g.type("\n")
            g.expect("net: wlan0 uses a manual address 192.168.1.50/24", "Apply in the Network form did not set the address")
            g.expect("net: saved network.conf", "the fixed address was not saved")
            g.pump(None, 3.0)
            g.shell()
            g.serial("poweroff\n")
            g.expect("Shutting down", "poweroff did not start")
            g.pump(None, 1.0)
        finally:
            g.close()
        settings, store, listing, network = inspect(tmp, sd)
        if "[wlan0]\naddress=192.168.1.50/24\ngateway=192.168.1.1\ndns=1.1.1.1\n" not in network:
            raise AssertionError("network.conf on the card does not hold the fixed address:\n" + network)
        if store < (32 << 20):
            raise AssertionError(f"the store is only {store} bytes")
        for want in ["/root/note.txt", "/projects/a.txt", "/root/Notes/old.txt"]:
            if want not in listing:
                raise AssertionError(f"{want} is not in the store")
        if "appearance = dark" not in settings or not settings.rstrip().endswith("end"):
            raise AssertionError("settings.txt on the card does not hold the dark appearance:\n" + settings)
        g = Guest(qemu, tmp, sd)
        try:
            g.expect("net: wlan0 uses a manual address 192.168.1.50/24", "the fixed address was not loaded at the second boot")
            g.expect("settings: loaded from the SD card", "the settings were not loaded at the second boot")
            login(g)
            if g.pixel(450, 102) > 120:
                raise AssertionError("the second boot did not come back in dark mode")
            g.shell()
            g.serial("cat /root/note.txt\n")
            g.expect("hello card", "the file in the home folder did not survive the restart")
            g.serial('wifi connect "Bramble Lab" bramble123\n')
            g.expect("connected to Bramble Lab", "the simulated Wi-Fi did not join")
            g.pump(None, 1.0)
            g.serial("ifconfig wlan0\n")
            g.expect("inet 192.168.1.50  netmask 255.255.255.0", "wlan0 did not take the saved fixed address")
            g.expect("config manual  gateway 192.168.1.1  dns 1.1.1.1", "ifconfig did not show the manual settings")
            g.serial("ifconfig wlan0 dhcp\n")
            g.expect("wlan0: using DHCP; saved for the next start", "ifconfig wlan0 dhcp did not save")
            g.serial("cat /projects/a.txt\n")
            g.expect("kept", "a folder made at the top level did not survive the restart")
            g.serial("cat /root/Notes/old.txt\n")
            g.expect("from the fat home", "the copied home file is missing")
            g.serial("ls /tmp; echo tmp-listed\n")
            g.expect("tmp-listed", "ls /tmp did not finish")
            if b"t.txt" in g.out[g.mark - 400:g.mark]:
                raise AssertionError("/tmp kept a file across the restart")
            g.send("sendkey meta_l-spc", 0.8)
            g.type("disk utility\n")
            g.expect("desktop: Files opened window 2 at ", "Disk Utility did not open from Spotlight")
            g.pump(None, 1.0)
            fx, fy, fw, fh = [int(v) for v in re.match(rb"(-?\d+) (-?\d+) (\d+)x(\d+)", g.out[g.mark:]).groups()]
            g.click(fx + 210 + 20 + 48, fy + fh - 20 - 12)
            g.expect("first aid: ", "First Aid did not run on the store")
            g.expect(": no problems found", "First Aid found problems on the store")
            g.serial("poweroff\n")
            g.expect("Shutting down", "poweroff did not start")
            g.pump(None, 1.0)
        finally:
            g.close()
        network = inspect(tmp, sd)[3]
        if "[wlan0]" in network:
            raise AssertionError("network.conf still holds wlan0 after ifconfig wlan0 dhcp:\n" + network)
    except AssertionError as e:
        print(f"\nFAIL: {e}")
        return 1
    finally:
        shutil.rmtree(tmp, ignore_errors=True)
    print("\nPASS: every folder kept in the card store (home, a new /projects, a copied FAT home file), /tmp cleared, settings and dark mode kept, a fixed Wi-Fi address set in System Settings kept and used after the restart then set back to DHCP with ifconfig, card clean in fsck_msdos and the store clean in its own check")
    return 0


if __name__ == "__main__":
    sys.exit(main())
