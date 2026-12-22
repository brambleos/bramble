#!/usr/bin/env python3
import hashlib
import os
import re
import select
import shutil
import socket
import socketserver
import threading
import statistics
import struct
import subprocess
import sys
import tempfile
import random
import time
import zlib

# One factor for every budget (scripts/wyse-run.py passes it for the emulated
# x86; the Pi leaves it at 1 and every wait keeps its current value).
SLOW = int(os.environ.get("BRAMBLE_SLOW", "1"))
TIMEOUT = 900 * SLOW
PROMPT = b"root@bramble:~# "
HELLO = "Hello from a Bramble app"
HASH = 64
ROW = 32
NAMES = {" ": "spc", "\n": "ret", ".": "dot", "-": "minus"}
RUNS = 200
PER_LINE = 20
TIMED = 20
UNKNOWN = [1000, 5000, 0]
PICTURES = (0, 0)
TEXTS = {"edit-crlf.txt": b"one\r\ntwo\r\n", "edit-nonl.txt": b"alpha\nbeta", "edit-bin.txt": b"abc\xff\xfe\ndef\n"}

APPS = [
    ("hello.app", [HELLO], 0),
    ("/Applications/hello.app", [HELLO], 0),
    ("cd /Applications && ./hello.app; cd", [HELLO], 0),
    ("exitcode.app", [], 7),
    ("null.app", ["null.app crashed: data abort reading 0x0 at pc 0x40000"], 139),
    ("kread.app", ["kread.app crashed: data abort reading 0x80000 at pc 0x40000"], 139),
    ("kread-virt.app", ["kread-virt.app crashed: data abort reading 0x40280000 at pc 0x40000"], 139),
    ("kexec.app", ["kexec.app crashed: instruction abort fetching 0x80000 at pc 0x80000"], 139),
    ("kexec-virt.app", ["kexec-virt.app crashed: instruction abort fetching 0x40280000 at pc 0x40280000"], 139),
    ("udf.app", ["udf.app crashed: undefined instruction at pc 0x40000"], 132),
    ("stack.app", ["stack.app crashed: stack overflow (writing 0x403f"], 139),
    ("badptr.app", ["\nok\r\n"], 0),
    ("fp.app", ["fp ok"], 0),
    ("big.app", ["big: 32 MiB zeroed and writable"], 0),
    ("sleeper.app", ["tick 1 at ", "tick 2 at ", "tick 3 at "], 0),
    ("sys.app", ["sys ok"] + [f"sys.app: unknown system call {n}\r\n" for n in UNKNOWN], 0),
    ("hello-rust.app one two", ["Hello from hello-rust on Bramble", "HOME /root", "argument one", "argument two"], 0),
    ("hello-c.app three", ["Hello from hello-c on Bramble", "HOME /root", "argument three"], 0),
    ("abi.app one \"two words\"", ["argc 3", "argv[0] abi.app", "argv[1] one", "argv[2] two words", "HOME /root", "AT_PAGESZ 4096", "AT_RANDOM 16 bytes ok", "kept", "abi ok"], 0),
    ("/Applications/abi.app", ["argc 1", "argv[0] /Applications/abi.app", "abi ok"], 0),
    ("mem.app crash", ["mem: writing to the read-only page", "mem.app crashed: data abort writing 0x"], 139),
    ("hello.app | wc -c", ["\n25\r\n"], 0),
    ("hello.app > /tmp/h.txt; cat /tmp/h.txt", [HELLO], 0),
    ("/Applications/none.app", ["sh: /Applications/none.app: No such file or directory"], 127),
    ("/etc/passwd", ["sh: /etc/passwd: Permission denied"], 126),
    ("echo nope > /tmp/x.app; chmod 755 /tmp/x.app; /tmp/x.app", ["x.app: not a Bramble app"], 126),
    ("none.app", ["sh: none.app: command not found"], 127),
    ("ls -l /Applications/hello.app | cut -c1-10", ["-r-xr-xr-x"], 0),
    ("hello.app", [HELLO], 0),
]
LINUX = [
    ("rhello.app one two", ["hello line"], ["Hello from Rust std on Bramble", "hash map of 1000 entries ok", "slept ", "read 10 bytes"], 3),
    ("chello.app one two", ["hello line"], ["Hello from C on Bramble", "pi is about 3.1416", "malloc of 10485760 bytes", "read 10 bytes"], 5),
    ("rpanic.app", [], ["panicked at", "this is the expected panic from rpanic"], 101),
    ("rfiles.app", [], ["created the folder", "read back 23 bytes", "listed 1 entries", "metadata length 23", "removed everything", "missing file gives NotFound"], 7),
    ("cfiles.app", [], ["created the folder", "read 2 lines", "listed 1 entries", "metadata length 23", "removed everything", "missing file gives ENOENT"], 8),
    ("rfiles-nohome.app", [], ["Permission denied"], 1),
    ("echo secret > /root/secret.txt; cread.app /root/secret.txt", [], ["cread: /root/secret.txt: Permission denied"], 1),
    ("cread.app /Applications/../root/secret.txt", [], ["cread: /Applications/../root/secret.txt: Permission denied"], 1),
    ("cread.app /Applications/hello.app", [], ["cread: read 256 bytes"], 0),
    ("portdemo.app", [], ["portdemo: 5050 from the child, 5050 here"], 0),
    ("cmakedemo.app one \"two three\"", [], ["cmakedemo: 3 words"], 0),
    ("rustdemo.app", [], ["rustdemo: child said \"portdemo: 55 from the child, 55 here\" and exited with 0", "rustdemo: missing program gives entity not found", "rustdemo: 4 threads summed 5000050000", "rustdemo: channel got 6"], 0),
    ("mkdir -p /srv; echo hi > /srv/cposix-secret; cposix.app", [], ["process ids ok", "foreground group ok", "fork and pipe ok", "1 MB through a pipe ok", "fork and exec ok", "exec of a missing file ok", "vfork and exec ok", "vfork child shares memory ok", "posix_spawn ok", "signal handler ok", "blocked signal waits ok", "kill a busy child ok", "kill a sleeping child ok", "ECHILD with no children ok", "SIGCHLD handler ok", "EPIPE when nobody reads ok", "SIGPIPE ends the writer ok", "setpgid ok", "threads with a mutex ok", "thread-local storage ok", "condition variable ping-pong ok", "timed wait ok", "exit from a thread ends the process ok", "kill a process with busy threads ok", "sockets need the network permission ok", "the shell needs the shell permission ok", "/etc/shadow needs the accounts permission ok", "sysinfo ok", "a file in /tmp ok", "socketpair between processes ok", "symlink ok", "readlink ok", "lstat sees the link ok", "stat follows the link ok", "read through the link ok", "O_NOFOLLOW ok", "hard link ok", "sandbox blocks other folders ok", "absolute link cannot escape ok", "relative link cannot escape ok", "link cannot create outside ok", "umask applies to new files ok", "umask applies to new folders ok", "truncate grows a file ok", "fadvise ok", "file mmap ok", "faccessat2 ok", "fcntl record locks ok", "fcntl unlock ok", "close drops record locks ok", "flock ok", "copy_file_range ok", "mkfifo ok", "read through a fifo ok", "unix socket bind ok", "unix socket connect and accept ok", "unix socket peer credentials ok", "connect with nobody listening ok", "SCM_RIGHTS passes a descriptor ok", "SIGCHLD carries the exit status ok", "SIGCHLD reports the killing signal ok", "sigtimedwait times out ok", "sigpending ok", "setitimer ok", "timer_create ok", "setpriority ok", "openat relative to /proc ok", "main thread stack from pthread_getattr_np ok", "mremap grows, moves and shrinks ok", "mremap of an unmapped address gives EFAULT ok", "clock_getres ok", "/proc/meminfo ok", "eventfd ok", "eventfd semaphore ok", "timerfd ok", "epoll ok", "cposix ok"], 0),
    ("cipc.app", [], ["shared anonymous memory survives fork ok", "process-shared mutex across fork ok", "process-shared semaphore ping-pong ok", "SEQPACKET socketpair ok", "memfd sent over SCM_RIGHTS ok", "SEQPACKET keeps message boundaries ok", "memfd mapped in the child is shared ok", "SEQPACKET sees the peer close ok", "memfd seals ok", "memfd read and fstat ok", "shm_open shared between processes ok", "/dev/shm stat ok", "shm_unlink ok", "mapping outlives shm_unlink ok", "SOCK_DGRAM socketpair keeps datagrams ok", "bound SOCK_DGRAM sendto and recvfrom ok", "empty SOCK_DGRAM gives EAGAIN ok", "SysV shared memory between processes ok", "shmctl IPC_STAT ok", "shmctl IPC_RMID and shmdt ok", "SysV semaphores between processes ok", "semop IPC_NOWAIT ok", "semtimedop times out ok", "semctl SETVAL and GETVAL ok", "semctl IPC_RMID ok", "4 GB PROT_NONE reservation ok", "parts of the reservation made writable ok", "the reservation costs no memory ok", "touching PROT_NONE faults ok", "MADV_DONTNEED zeroes ok", "unmap the reservation ok", "32 GB reservation ok", "RLIMIT_NOFILE raised past 1024 ok", "100 threads ok", "sched_getaffinity and sched_setaffinity ok", "sysconf CPU count ok", "prctl ok", "membarrier query ok", "rseq and clone3 give ENOSYS ok", "statx ok", "sigaltstack, getrandom and set_robust_list ok", "posix_fallocate ok", "/proc/self/maps ok", "/proc/self/exe ok", "/proc/self/status ok", "/proc/cpuinfo ok", "/sys/devices/system/cpu/online ok", "fdatasync, sync, syncfs and sync_file_range ok", "msync ok", "close_range ok", "times ok", "waitid ok", "sigsuspend ok", "waitpid with a SIGCHLD handler ok", "ramfs: read sees writes through a shared file mapping ok", "ramfs: the mapping sees pwrite ok", "ramfs: two mappings of one file share pages ok", "ramfs: another process's mapping of the file is shared ok", "ramfs: msync and munmap write the file ok", "ramfs: a semaphore in a shared file mapping works across processes ok", "ramfs: /proc/self/maps names the mapped file ok", "SO_PASSCRED and SCM_CREDENTIALS ok", "/dev/shm lists shm_open names ok", "F_SEAL_WRITE waits for writable mappings ok", "getxattr gives ENOTSUP ok", "JIT code runs after mprotect and __clear_cache ok", "rewritten JIT code runs on every thread ok", "write with execute still refused ok", "cache maintenance on an untouched executable page ok", "cipc ok"], 0),
    ("cipc.app futex-wake | cipc.app futex-hold", [], ["futex wake from another program ok"], 0),
    ("cpty.app", [], ["/dev/zero ok", "/dev/urandom ok", "/dev/full gives ENOSPC ok", "open a pty ok", "ttyname ok", "slave is a character device ok", "canonical line ok", "echo with ONLCR ok", "erase ok", "no line yet gives EAGAIN ok", "line completes ok", "raw mode ok", "raw read ok", "raw output ok", "window size ok", "select times out ok", "select sees data ok", "openpty ok", "master sees hangup ok", "getresuid ok", "/etc/shadow with the accounts permission ok", "drop to another user ok", "sh -c on a pty ok", "sh -c exits ok", "interactive shell starts ok", "interactive command ok", "Ctrl-C stops a command ok", "text typed during a command ok", "Ctrl-D ends the shell ok", "exec of a shell command ok", "popen ok", "cpty ok"], 0),
]
SHELL = [
    ("uname -a", ["Bramble bramble"], 0),
    ("seq 1 5 | sort -r | head -n 2 | tr '\\n' ' '; echo", ["5 4 "], 0),
    ("cd /tmp && mkdir -p a && echo still here > a/f && cat a/f; cd", ["still here"], 0),
    ("sha512sum /dev/null | cut -c1-16", ["cf83e1357eefb8bd"], 0),
    ("cat nothing", ["cat: nothing: No such file or directory"], 1),
]


def fail(why):
    print(f"\nFAIL: {why}")
    raise SystemExit(1)


def rehash(data):
    body = bytes(data[:-HASH])
    return body + hashlib.sha512(body).digest()


def segments(app):
    at, count = struct.unpack_from("<II", app, 52)
    rows = [struct.unpack_from("<QIIQQ", app, at + ROW * i) for i in range(count)]
    return at, rows


def broken(hello):
    out = {}
    flip = bytearray(hello)
    flip[len(flip) // 2] ^= 0x40
    out["flip.app"] = (bytes(flip), "damaged (hash does not match)")
    half = len(hello) // 2
    out["short.app"] = (hello[:half], f"damaged (truncated: {half} of {len(hello)} bytes)")
    out["text.app"] = (b"just some text\n", "not a Bramble app")
    table, rows = segments(hello)
    code = next(i for i, r in enumerate(rows) if r[2] & 4)
    data = next(i for i, r in enumerate(rows) if not r[2] & 4)
    relocs = struct.unpack_from("<I", hello, 60)[0]
    manifest = struct.unpack_from("<I", hello, 44)[0]

    def edit(name, why, *changes):
        d = bytearray(hello)
        for at, fmt, value in changes:
            struct.pack_into(fmt, d, at, value)
        out[name] = (rehash(d), why)

    edit("wx.app", f"refused (segment {code} is writable and executable)", (table + ROW * code + 12, "<I", 6))
    edit("overlap.app", "damaged (segments 0 and 1 overlap)", (table + ROW + 16, "<Q", rows[0][3]))
    edit("past.app", "damaged (the data of segment 0 is outside the file)", (table, "<Q", len(hello)))
    edit("wrap.app", "damaged (the data of segment 0 is outside the file)", (table, "<Q", 2**64 - 8))
    edit("table.app", "damaged (the segment table is outside the file)", (52, "<I", len(hello) - 40))
    edit("count.app", "damaged (1000 segments, expected 1 to 16)", (56, "<I", 1000))
    edit("relocs.app", "damaged (4294967295 relocations, the most is 1000000)", (64, "<I", 2**32 - 1))
    edit("version.app", "format version 3 is not supported (this Bramble runs version 1)", (8, "<H", 3))
    edit("flags.app", "unknown flags 0x1", (10, "<H", 1))
    edit("image.app", "damaged (image size 0x40000000 is not a page multiple up to 256 MiB)", (32, "<Q", 1 << 30))
    edit("stacksize.app", "damaged (stack size 0x1000 is not a page multiple", (40, "<I", 4096))
    edit("entry.app", f"damaged (entry point {rows[data][3]:#x} is not in an execute segment)", (24, "<Q", rows[data][3]))
    edit("relocx.app", f"refused (relocation 0 at {rows[code][3]:#x} is in an execute segment)", (relocs, "<Q", rows[code][3]))
    edit("manifest.app", "damaged (unknown manifest key 'nome')", (manifest, "4s", b"nome"))
    return out


def png(w, h):
    rows = b"".join(b"\x00" + bytes(v for x in range(w) for v in (x * 255 // w, y * 255 // h, 128)) for y in range(h))
    def chunk(kind, data):
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0)) + chunk(b"IDAT", zlib.compress(rows)) + chunk(b"IEND", b"")


def bmp(w, h):
    stride = (w * 3 + 3) & ~3
    pixels = b"".join(bytes(v for x in range(w) for v in (128, y * 255 // h, x * 255 // w)) + bytes(stride - w * 3) for y in range(h))
    header = b"BM" + struct.pack("<IHHI", 54 + len(pixels), 0, 0, 54)
    info = struct.pack("<IiiHHIIiiII", 40, w, h, 1, 24, 0, len(pixels), 2835, 2835, 0, 0)
    return header + info + pixels


def pictures(stage):
    made = {"pic-ok.png": png(64, 48), "pic-ok.bmp": bmp(40, 30)}
    tmp = tempfile.mkdtemp(prefix="bramble-pics-")
    try:
        src = os.path.join(tmp, "src.png")
        open(src, "wb").write(made["pic-ok.png"])
        for fmt, ext in (("jpeg", "jpg"), ("gif", "gif")):
            out = os.path.join(tmp, f"out.{ext}")
            subprocess.run(["sips", "-s", "format", fmt, src, "--out", out], check=True, capture_output=True)
            made[f"pic-ok.{ext}"] = open(out, "rb").read()
    finally:
        shutil.rmtree(tmp, ignore_errors=True)
    rng = random.Random(7)
    damaged = 0
    for name, data in list(made.items()):
        ext = name.rsplit(".", 1)[1]
        for i, cut in enumerate([1, 2, 8, 16, 24, 33, 50, 64, 100, 200, len(data) // 2, len(data) - 1]):
            made[f"pic-cut{i}.{ext}"] = data[:cut]
            damaged += 1
        for i in range(24):
            bad = bytearray(data)
            for _ in range(1 + i % 4):
                at = rng.randrange(min(len(bad), 160 if i % 2 else len(bad)))
                bad[at] = rng.choice([0, 0xFF, rng.randrange(256)])
            made[f"pic-flip{i}.{ext}"] = bytes(bad)
            damaged += 1
        big = bytearray(data)
        if ext == "png":
            big[16:24] = struct.pack(">II", 0x7FFFFFFF, 0x7FFFFFFF)
        elif ext == "bmp":
            big[18:26] = struct.pack("<ii", 0x7FFFFFFF, -0x7FFFFFFF)
        elif ext == "gif":
            big[6:10] = b"\xff\xff\xff\xff"
        else:
            sof = big.find(b"\xff\xc0")
            if sof > 0:
                big[sof + 5:sof + 9] = b"\xff\xff\xff\xff"
        made[f"pic-huge.{ext}"] = bytes(big)
        damaged += 1
    for name, data in made.items():
        open(os.path.join(stage, name), "wb").write(data)
    return len(made), damaged


def make_initrd(apps_dir, cpio, extra=()):
    with open(os.path.join(apps_dir, "hello.app"), "rb") as f:
        hello = f.read()
    stage = cpio + ".d"
    shutil.rmtree(stage, ignore_errors=True)
    os.makedirs(stage)
    for name in os.listdir(apps_dir):
        if name.endswith(".app"):
            shutil.copy(os.path.join(apps_dir, name), stage)
    bad = broken(hello)
    for name, (data, _) in bad.items():
        with open(os.path.join(stage, name), "wb") as f:
            f.write(data)
    global PICTURES
    PICTURES = pictures(stage)
    for name, data in TEXTS.items():
        with open(os.path.join(stage, name), "wb") as f:
            f.write(data)
    mkcpio = os.path.join(os.path.dirname(os.path.abspath(__file__)), "mkcpio.py")
    subprocess.run([sys.executable, "-I", mkcpio, cpio, f"apps={stage}", *extra], check=True)
    return bad


class Guest:
    def __init__(self, qemu):
        self.sock = os.path.join(tempfile.mkdtemp(prefix="bramble-"), "monitor")
        cmd = qemu + ["-monitor", f"unix:{self.sock},server,nowait"]
        self.proc = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        self.out = b""
        self._lock = threading.Lock()
        self._dead = False
        self.deadline = time.time() + TIMEOUT
        self.mon = None
        threading.Thread(target=self._drain, daemon=True).start()

    def _drain(self):
        # The pipe has its own reader: when the main thread is busy elsewhere
        # (a viewer socket, a file to appear) the 64 KiB pipe would fill and
        # QEMU's monitor would stop answering.
        while True:
            chunk = os.read(self.proc.stdout.fileno(), 65536)
            if not chunk:
                self._dead = True
                return
            with self._lock:
                self.out += chunk
            sys.stdout.write(chunk.decode(errors="replace"))
            sys.stdout.flush()

    def read(self, seconds):
        time.sleep(seconds)
        return not self._dead

    def wait(self, pattern, seconds, since):
        end = min(self.deadline, time.time() + seconds * SLOW)
        while True:
            with self._lock:
                snapshot = self.out
            m = re.compile(pattern).search(snapshot, since)
            if m or time.time() >= end or self._dead:
                return m
            time.sleep(0.05)

    def send(self, text):
        self.proc.stdin.write(text.encode())
        self.proc.stdin.flush()

    def run(self, command, seconds=60):
        start = len(self.out)
        self.send(command + "; echo end $?\r")
        m = self.wait(rb"end (\d+)\r\n", seconds, start)
        if not m:
            fail(f"'{command}' did not finish within {seconds} s")
        if not self.wait(re.escape(PROMPT), 10, m.end()):
            fail(f"no prompt after '{command}'")
        echo = self.out.find(b"end $?", start)
        begin = self.out.find(b"\n", echo) if echo >= 0 else start
        return self.out[begin : m.start()].decode(errors="replace"), int(m.group(1))

    def check(self, command, expect, status, seconds=60):
        text, got = self.run(command, seconds)
        for e in expect:
            if e not in text:
                fail(f"'{command}' did not print {e!r}")
        if got != status:
            fail(f"'{command}' ended with {got}, expected {status}")
        return text

    def timed(self, command, done):
        took = []
        for _ in range(TIMED):
            start = len(self.out)
            t = time.perf_counter()
            self.send(command + "\r")
            m = self.wait(re.escape(done), 10, start)
            if not m or not self.wait(re.escape(PROMPT), 10, m.end()):
                fail(f"'{command}' did not finish")
            took.append((time.perf_counter() - t) * 1000)
        return statistics.median(took), min(took)

    def interrupt(self, command, started, delay):
        start = len(self.out)
        self.send(command + "\r")
        if not self.wait(re.escape(started.encode()), 10, start):
            fail(f"'{command}' did not start")
        time.sleep(delay)
        mark = len(self.out)
        t = time.perf_counter()
        self.send("\x03")
        m = self.wait(re.escape(PROMPT), 1.0, mark)
        took = (time.perf_counter() - t) * 1000
        if not m or b"^C" not in self.out[mark : m.start()]:
            fail(f"Ctrl-C did not stop '{command}' within 1 s")
        start = len(self.out)
        self.send("echo end $?\r")
        m = self.wait(rb"end (\d+)\r\n", 10, start)
        if not m or m.group(1) != b"130":
            fail(f"'{command}' stopped by Ctrl-C did not return 130")
        self.wait(re.escape(PROMPT), 10, m.end())
        return took

    def heap(self):
        line = "free -b; " + "hello.app; " * PER_LINE + "free -b"
        self.check(line, [HELLO], 0)
        before, after = [], []
        for _ in range(RUNS // PER_LINE):
            text = self.check(line, [HELLO], 0)
            used = [int(u) for u in re.findall(r"Mem:\s+\d+\s+(\d+)", text)]
            if len(used) != 2 or text.count(HELLO) != PER_LINE:
                fail("could not read free -b around the hello.app runs")
            before.append(used[0])
            after.append(used[1])
        if len(set(before)) > 1 or len(set(after)) > 1 or after[0] > before[0]:
            fail(f"memory use grew over {RUNS} hello.app runs: before {before}, after {after}")
        return after[-1] - before[0]

    def session(self, command, steps, status=0, seconds=30):
        start = len(self.out)
        self.send(command + "; echo end $?\r")
        if steps and not self.wait(re.escape(b"\x1b[?1049h"), seconds, start):
            fail(f"'{command}' did not switch to the alternate screen")
        for keys, want in steps:
            mark = len(self.out)
            for chunk in keys if isinstance(keys, list) else [keys]:
                if chunk:
                    self.send(chunk)
                    time.sleep(0.15)
            pattern = want if isinstance(want, re.Pattern) else re.compile(re.escape(want.encode())) if want else None
            if pattern and not self.wait(pattern, seconds, mark):
                fail(f"'{command}': no {want!r} after sending {keys!r}")
        m = self.wait(rb"end (\d+)\r\n", seconds, start)
        if not m:
            fail(f"'{command}' did not end")
        if not self.wait(re.escape(PROMPT), 10, m.end()):
            fail(f"no prompt after '{command}'")
        if int(m.group(1)) != status:
            fail(f"'{command}' ended with {m.group(1).decode()}, expected {status}")
        text = self.out[start:m.start()]
        if b"\x1b[?1049h" in text and not text.rfind(b"\x1b[?1049l") > text.rfind(b"\x1b[?1049h"):
            fail(f"'{command}' left the alternate screen on")
        return text.decode(errors="replace")

    def same(self, path, data):
        self.check(f"sha512sum {path}", [hashlib.sha512(data).hexdigest()], 0)

    def sdk_apps(self):
        self.session("bterm.app", [
            ("", "Bramble Terminal"),
            ("cd /Applications\r", None),
            ("wc -c pic-ok.png\r", re.compile(rb"\d+ pic-ok\.png")),
            ("hello.app\r", "an app cannot be started from inside another app yet"),
            ("echo typed-before\x03", re.compile(rb"\$ echo typed-before.*?\^C", re.S)),
            ("\x14", "tab 2/2  /Applications"),
            ("cd /root\r", "tab 2/2  /root"),
            ("\x1b1", "tab 1/2  /Applications"),
            ("\x1b[6;5~", "tab 2/2  /root"),
            ("\x1b[D", "tab 2/2  /root"),
            ("\x1b[1;3D", "tab 1/2  /Applications"),
            ("exit\r", "bterm  /root"),
            ("\x04", None),
        ])
        self.session("bedit.app /root/t.txt", [
            ("", "(new file)"),
            (["hello", "\r", "world", "\x13"], "saved /root/t.txt (2 lines)"),
            (["!", "\x1a"], "undone"),
            ("\x11", "Unsaved changes. Ctrl-S saves"),
            ("\x11", None),
        ])
        self.same("/root/t.txt", b"hello\nworld\n")
        listing = self.check("ls -a /root", [], 0)
        if "bedit-save" in listing:
            fail("bedit left its temporary save file behind")
        self.session("bedit.app /root/t.txt", [
            ("", "/root/t.txt"),
            (["Z", "\x0f", "/root/other.txt\r"], "Y throws them away"),
            ("n", "kept your changes"),
            ("\x11", "Unsaved changes"),
            ("\x11", None),
        ])
        self.same("/root/t.txt", b"hello\nworld\n")
        for name, keys, after in [
            ("edit-crlf.txt", ["X"], b"Xone\r\ntwo\r\n"),
            ("edit-nonl.txt", ["\x05", "!"], b"alpha!\nbeta"),
        ]:
            self.check(f"cp /Applications/{name} /root/{name}", [], 0)
            self.session(f"bedit.app /root/{name}", [
                ("", f"/root/{name}"),
                (keys + ["\x13"], f"saved /root/{name} (2 lines)"),
                ("\x11", None),
            ])
            self.same(f"/root/{name}", after)
        self.check("cp /Applications/edit-bin.txt /root/edit-bin.txt", [], 0)
        self.session("bedit.app /root/edit-bin.txt", [
            ("", "open read-only"),
            ("\x13", "this file is open read-only"),
            (["\x14", "\r"], "saving here would change the bytes"),
            ("\x11", None),
        ])
        self.same("/root/edit-bin.txt", TEXTS["edit-bin.txt"])
        text = self.session("bview.app --check /Applications", [], seconds=300)
        m = re.search(r"bview: (\d+) decoded, (\d+) refused", text)
        if not m or int(m.group(1)) + int(m.group(2)) != PICTURES[0]:
            fail(f"bview --check did not report all {PICTURES[0]} pictures")
        for want in ["pic-ok.png: 64x48", "pic-ok.jpg: 64x48", "pic-ok.gif: 64x48", "pic-ok.bmp: 40x30"]:
            if want not in text:
                fail(f"bview --check did not decode {want!r}")
        for ext in ["png", "jpg", "gif", "bmp"]:
            for bad in [f"pic-huge.{ext}: ", f"pic-cut0.{ext}: "]:
                line = next((l for l in text.split("\n") if bad in l), "")
                if not line or re.search(r": \d+x\d+", line):
                    fail(f"bview --check did not refuse {bad.rstrip(': ')}: {line.strip()!r}")
        self.session("bview.app /Applications/pic-ok.png", [
            ("", "64x48"),
            ("f", "fit:"),
            ("q", None),
        ])
        return int(m.group(1)), int(m.group(2))

    def keyboard(self):
        for _ in range(50):
            try:
                self.mon = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
                self.mon.connect(self.sock)
                break
            except OSError:
                time.sleep(0.1)
        start = len(self.out)
        for c in "echo typed\n":
            self.mon.sendall(f"sendkey {NAMES.get(c, c)}\n".encode())
            time.sleep(0.15)
        if not self.wait(rb"\r\ntyped\r\n", 15, start):
            fail("typing on the USB keyboard after the apps did not work")

    def close(self):
        if self.mon:
            self.mon.close()
        if self.proc.poll() is None:
            self.proc.kill()


SOCK_CHECKS = ["getaddrinfo reads /etc/hosts", "resolv.conf lists a nameserver", "TCP connect", "setsockopt TCP_NODELAY", "getsockname and getpeername", "TCP send", "TCP reply and end of stream", "300 KB over TCP", "non-blocking connect", "non-blocking read gives EAGAIN", "connection refused", "UDP sendto", "UDP reply", "SO_RCVTIMEO", "poll times out", "bind and listen", "accept with nothing waiting gives EAGAIN", "TCP accept", "served a connection"]
GUEST_PORT = 7000


class Lines(socketserver.StreamRequestHandler):
    def handle(self):
        line = self.rfile.readline().decode(errors="replace").rstrip("\n")
        if line.startswith("echo "):
            self.wfile.write(line[5:].upper().encode() + b"\n")
        elif line.startswith("bulk "):
            n = int(line[5:])
            data = bytes(ord("a") + i % 26 for i in range(n))
            self.wfile.write(data)


class Pong(socketserver.BaseRequestHandler):
    def handle(self):
        data, sock = self.request
        if data == b"ping":
            sock.sendto(b"pong", self.client_address)


def serve_sockets():
    tcp = socketserver.ThreadingTCPServer(("127.0.0.1", 0), Lines)
    udp = socketserver.ThreadingUDPServer(("127.0.0.1", 0), Pong)
    for s in (tcp, udp):
        s.daemon_threads = True
        threading.Thread(target=s.serve_forever, daemon=True).start()
    return tcp.server_address[1], udp.server_address[1]


def free_port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def call_guest(g, port, result):
    deadline = time.time() + 120
    while b"csock: listening on" not in g.out and time.time() < deadline:
        time.sleep(0.1)
    while time.time() < deadline:
        try:
            with socket.create_connection(("127.0.0.1", port), timeout=10) as c:
                c.sendall(b"hello server\n")
                reply = b""
                while chunk := c.recv(256):
                    reply += chunk
                if reply:
                    result.append(reply)
                    return
        except OSError:
            pass
        time.sleep(0.3)


def main():
    apps_dir, cpio, qemu = sys.argv[1], sys.argv[2], sys.argv[3:]
    sockets = any("virtio-net" in a for a in qemu)
    host_port = free_port()
    qemu = [a + f",hostfwd=tcp:127.0.0.1:{host_port}-:{GUEST_PORT}" if a.startswith("user,id=n0") else a for a in qemu]
    bad = make_initrd(apps_dir, cpio)
    g = Guest(qemu)
    try:
        if not g.wait(rb"bramble login: ", 120, 0):
            fail("no login prompt")
        if not re.search(rb"initrd: \d+ files", g.out):
            fail("the kernel found no initrd")
        g.send("root\r")
        time.sleep(0.3)
        g.send("root\r")
        if not g.wait(re.escape(PROMPT), 20, 0):
            fail("root could not log in over serial")
        for command, expect, status in APPS:
            text = g.check(command, expect, status)
            if command == "sys.app" and text.count("unknown system call") != len(UNKNOWN):
                fail("an unknown system call was reported more than once in one run")
        for command, lines, expect, status in LINUX:
            start = len(g.out)
            g.send(command + "; echo end $?\r")
            if not g.wait(re.escape(command.encode()) + rb"; echo end \$\?\r\n", 10, start):
                fail(f"'{command}' did not start")
            time.sleep(0.5)
            for line in lines:
                g.send(line + "\r")
                time.sleep(0.3)
            m = g.wait(rb"end (\d+)\r\n", 60, start)
            if not m:
                fail(f"'{command}' did not finish")
            text = g.out[start:].decode(errors="replace")
            for e in expect:
                if e not in text:
                    fail(f"'{command}' did not print {e!r}")
            if int(m.group(1)) != status:
                fail(f"'{command}' ended with {m.group(1).decode()}, expected {status}")
        if sockets:
            tcp, udp = serve_sockets()
            served = []
            caller = threading.Thread(target=call_guest, args=(g, host_port, served), daemon=True)
            caller.start()
            g.check(f"csock.app 10.0.2.2 {tcp} {udp} {GUEST_PORT}", [c + " ok" for c in SOCK_CHECKS] + ["csock ok"], 0)
            caller.join(5)
            if served != [b"HELLO SERVER\n"]:
                fail(f"the Mac got {served!r} from the guest's server socket")
        start = len(g.out)
        g.send("echo-lines.app\r")
        if not g.wait(rb"echo-lines\.app\r\n", 10, start):
            fail("echo-lines.app did not start")
        g.send("first line\r")
        time.sleep(0.2)
        g.send("second line\r")
        time.sleep(0.2)
        g.send("\x04")
        if not g.wait(rb"echo-lines: end of input", 20, start):
            fail("echo-lines.app did not end on Ctrl-D")
        if not g.wait(re.escape(PROMPT), 10, len(g.out) - 200):
            fail("no prompt after echo-lines.app")
        text = g.out[start:].decode(errors="replace")
        upper = "".join(c for c in text if c.isupper() or c == " ")
        for want in ["FIRST LINE", "SECOND LINE"]:
            if want.replace(" ", "") not in upper.replace(" ", ""):
                fail(f"echo-lines.app did not echo {want!r}")
        if "echo-lines: end of input" not in text:
            fail("echo-lines.app did not print its end message")
        before = g.check("free -m | head -n 2 | tail -n 1 | cut -c1-24", ["Mem:"], 0)
        g.check("mem.app", ["munmap: half a mapping unmapped, the other half kept", "mem: edge cases checked", "mem ok"], 0)
        after = g.check("free -m | head -n 2 | tail -n 1 | cut -c1-24", ["Mem:"], 0)
        if before.split("\n")[-2:] != after.split("\n")[-2:]:
            fail("free memory changed after mem.app")
        for name, (_, why) in bad.items():
            g.check(name, [f"{name}: {why}"], 126)
        spin = g.interrupt("spin.app", "spin.app\r\n", 0.5)
        sleeper = g.interrupt("sleeper.app", "tick 1 at ", 0.05)
        growth = g.heap()
        hello, hello_min = g.timed("hello.app", HELLO.encode() + b"\r\n")
        true, true_min = g.timed("true", b"\r\n")
        bench = g.check("bench.app", ["syscall round trip: "], 0)
        ns = re.search(r"syscall round trip: (\d+) ns", bench).group(1)
        for command, expect, status in SHELL:
            g.check(command, expect, status)
        decoded, refused = g.sdk_apps()
        g.keyboard()
        start = len(g.out)
        g.send("poweroff\r")
        if not g.wait(rb"input test: done", 20, start):
            fail("poweroff did not end the test")
        g.proc.wait(timeout=20)
        g.read(0.5)
        if g.proc.returncode != 0:
            fail(f"kernel exited with {g.proc.returncode}")
        print(
            f"\nPASS: {len(APPS)} app runs, {len(bad)} broken files refused, Ctrl-C on spin in {spin:.1f} ms "
            f"and on sleeper in {sleeper:.1f} ms, {RUNS} hello.app runs with memory use {growth:+d} bytes, "
            f"hello.app {hello:.2f} ms median ({hello_min:.2f} min) command to prompt vs true {true:.2f} ms "
            f"({true_min:.2f} min), syscall round trip {ns} ns, {len(SHELL)} shell checks and USB typing, "
            f"bterm, bedit and bview sessions, bview decoded {decoded} and refused {refused} of {PICTURES[0]} pictures "
            f"({PICTURES[1]} damaged)" + (f", {len(SOCK_CHECKS)} socket checks" if sockets else "")
        )
        return 0
    finally:
        g.close()


if __name__ == "__main__":
    sys.exit(main())
