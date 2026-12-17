#!/usr/bin/env python3
"""Compare the kernel's copies of the C library's numbers with the headers.

Every `const NAME: int = value;` under src/ whose name is also a macro of
musl's public headers (MIT; the copy that comes with Zig) is compared with
what that macro is worth for x86_64 and for aarch64. The compiler works the
macros out, so there is no second list of numbers here to go wrong.

    scripts/abi-check.py [--root DIR] [--all]

Our own programs (system/, sdk/, user/) make their calls with the numbers of the
board they are built for, so there every SYS_ name is compared with the header of
the processor its `#[cfg(target_arch)]` line names, and with both without one.

A number in kernel code that both boards share has to be right for both, or right for
the Pi: there the Wyse's calls pass through arch/x86_64/syscall_adapter.rs first,
which gives them the Pi's form. Fails when one is wrong. --all also lists the
names the headers do not know.
"""
import argparse, os, re, subprocess, sys, tempfile

HEADERS = """aio.h dirent.h dlfcn.h elf.h errno.h fcntl.h ftw.h glob.h limits.h link.h mntent.h mqueue.h
net/if.h net/if_arp.h net/route.h netdb.h netinet/icmp6.h netinet/in.h netinet/ip.h netinet/ip_icmp.h
netinet/tcp.h netinet/udp.h netpacket/packet.h poll.h pty.h sched.h semaphore.h signal.h spawn.h stdint.h
stdio.h stdlib.h sys/auxv.h sys/epoll.h sys/eventfd.h sys/fanotify.h sys/file.h sys/inotify.h sys/ioctl.h
sys/ipc.h sys/membarrier.h sys/mman.h sys/mount.h sys/msg.h sys/param.h sys/personality.h sys/pidfd.h
sys/prctl.h sys/ptrace.h sys/quota.h sys/random.h sys/reboot.h sys/resource.h sys/select.h sys/sem.h
sys/sendfile.h sys/shm.h sys/signalfd.h sys/socket.h sys/soundcard.h sys/stat.h sys/statfs.h sys/statvfs.h
sys/swap.h sys/syscall.h sys/sysinfo.h sys/syslog.h sys/time.h sys/timerfd.h sys/times.h sys/timex.h
sys/ttydefaults.h sys/types.h sys/uio.h sys/un.h sys/user.h sys/utsname.h sys/vt.h sys/kd.h sys/wait.h
sys/xattr.h syslog.h termios.h time.h ucontext.h unistd.h utime.h""".split()

# Files whose plain names are system calls (READ is read's number).
CALLS = ("src/shell/fast.rs", "src/shell/compat.rs")

# Names that mean something else where they stand: the kernel's own limits,
# hardware registers, other protocols. "FILE NAME", and why.
OTHER = {
    "src/app.rs PATH_MAX": "the longest program path the program table takes",
    "src/kiosk.rs ARG_MAX": "the kiosk's own limits",
    "src/kiosk.rs PATH_MAX": "the kiosk's own limits",
    "src/shell/gui_jobs.rs PATH_MAX": "the window server's own limit",
    "src/winserver/picture.rs PATH_MAX": "the window server's own limit",
    "src/shell/seccomp.rs PATH_MAX": "the longest path through a filter",
    "src/syscall.rs NAME_MAX": "HOST_NAME_MAX",
    "src/shell/mod.rs NAME_MAX": "the longest account name",
    "src/winserver/mod.rs NAME_MAX": "the window server's own limit",
    "src/fs/cpio.rs NAME_MAX": "the archive format's",
    "src/net/pf/state.rs TIME_WAIT": "the firewall's own list of states",
    "src/hda/regs.rs VMIN": "a sound controller register",
    "src/usb/xhci.rs PIPE_BUF": "the USB driver's buffer",
    "src/netfs/smb.rs ECHO": "an SMB command",
    "src/arch/aarch64/semihost.rs SYS_EXIT": "the debugger's call, not the kernel's",
    "src/shell/seccomp.rs SYS_SECCOMP": "siginfo's si_code",
    "src/arch/x86_64/signal.rs SYS_SECCOMP": "siginfo's si_code",
    "src/arch/x86_64/user_regs.rs NGREG": "user_regs_struct has 27, a signal's gregset 23",
    "src/shell/altstack.rs MINSIGSTKSZ": "arm64's kernel takes 5 KB and its library names 6; the Wyse has its own line",
}
# The library counts the signals from 0 and lets O_ACCMODE cover O_PATH.
OTHER_NAMES = {"NSIG", "O_ACCMODE", "PAGE_SIZE"}

CONST = re.compile(r"^[ \t]*(?:pub(?:\([a-z: ]+\))?[ \t]+)?const[ \t]+([A-Z][A-Z0-9_]*)[ \t]*:[ \t]*"
                   r"([iu](?:8|16|32|64|size))[ \t]*=[ \t]*([^;]+);", re.M)
SUFFIX = re.compile(r"(?<=[0-9a-fA-F_])(?:[iu](?:8|16|32|64|size))\b")


def zig_lib():
    out = subprocess.run(["zig", "env"], capture_output=True, text=True, check=True).stdout
    return re.search(r'"?lib_dir"?\s*[:=]\s*"([^"]+)"', out).group(1)


def rust_value(expr, known):
    e = re.sub(r"//.*", "", expr).strip()
    e = re.sub(r"\bas\s+[iu](?:8|16|32|64|size)\b", "", e)
    e = SUFFIX.sub("", e)
    e = re.sub(r"\b(?:[a-z_]\w*::)+([A-Z])", r"\1", e)
    e = e.replace("!", "~")
    if not re.fullmatch(r"[\w\s|&^~+\-*/%()<>]+", e):
        return None
    try:
        return eval(e.replace("/", "//"), {"__builtins__": {}}, known)
    except Exception:
        return None


def collect(root):
    found = []
    for folder, _, files in os.walk(os.path.join(root, "src")):
        for name in sorted(files):
            if not name.endswith(".rs"):
                continue
            path = os.path.join(folder, name)
            text = open(path, encoding="utf-8").read()
            known, items = {}, list(CONST.finditer(text))
            for _ in range(3):
                for m in items:
                    v = rust_value(m[3], known)
                    if v is not None:
                        known.setdefault(m[1], v)
            for m in items:
                v = rust_value(m[3], known)
                line = text.count("\n", 0, m.start(1)) + 1
                found.append((os.path.relpath(path, root), line, m[1], v, m[3].strip()))
    return found


def programs(root):
    """The SYS_ numbers of our own programs: (path, line, name, value, processors)."""
    found = []
    cfg = re.compile(r'#\[cfg\(target_arch = "(x86_64|aarch64)"\)\]\s*$')
    for top in ("system", "sdk", "user"):
        for folder, inside, files in os.walk(os.path.join(root, top)):
            inside[:] = [d for d in inside if d not in ("target", "build")]
            for name in sorted(files):
                if not name.endswith(".rs"):
                    continue
                path = os.path.join(folder, name)
                text = open(path, encoding="utf-8").read()
                for m in CONST.finditer(text):
                    if not m[1].startswith("SYS_"):
                        continue
                    before = text[:m.start()].rstrip("\n")
                    only = cfg.search(before[before.rfind("\n") + 1:])
                    line = text.count("\n", 0, m.start(1)) + 1
                    found.append((os.path.relpath(path, root), line, m[1], rust_value(m[3], {}),
                                  (only[1],) if only else ("x86_64", "aarch64")))
    return found


def musl(arch, names, work):
    lib = os.path.join(zig_lib(), "libc", "include")
    inc = [os.path.join(lib, f"{arch}-linux-musl"), os.path.join(lib, "generic-musl")]
    heads = [h for h in HEADERS if any(os.path.exists(os.path.join(d, h)) for d in inc)]
    top = "#define _GNU_SOURCE\n" + "".join(f"#include <{h}>\n" for h in heads)
    flags = ["zig", "cc", "-target", f"{arch}-linux-musl", "-w"]
    src = os.path.join(work, f"{arch}.c")
    open(src, "w").write(top)
    dump = subprocess.run(flags + ["-E", "-dM", src], capture_output=True, text=True, check=True).stdout
    macros = set(re.findall(r"^#define (\w+)(?= )", dump, re.M))
    want = sorted(n for n in names if n in macros)
    while True:
        body = "".join(f"const unsigned long long v_{n} = (unsigned long long)({n});\n" for n in want)
        open(src, "w").write(top + body)
        r = subprocess.run(flags + ["-ferror-limit=0", "-S", "-o", src + ".s", src], capture_output=True, text=True)
        if r.returncode == 0:
            break
        first = top.count("\n") + 1
        bad = {want[int(n) - first] for n in re.findall(rf"{re.escape(arch)}\.c:(\d+):\d+: error", r.stderr)
               if int(n) >= first}
        if not bad:
            sys.exit(r.stderr[:2000])
        want = [n for n in want if n not in bad]
    asm = open(src + ".s").read()
    vals = {m[1]: int(m[2]) for m in re.finditer(r"^v_(\w+):\n\s+\.(?:quad|xword)\s+(-?\d+)", asm, re.M)}
    return vals


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--root", default=os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
    ap.add_argument("--all", action="store_true")
    a = ap.parse_args()
    found = collect(a.root)
    names = {f[2] for f in found}
    ours = programs(a.root)
    names |= {f[2] for f in ours}
    names |= {"SYS_" + re.sub("^(A|SYS)_", "", n).lower() for n in names}
    with tempfile.TemporaryDirectory() as work:
        x86, arm = musl("x86_64", names, work), musl("aarch64", names, work)
    mask = (1 << 64) - 1
    good = wrong = unknown = split = other = 0
    for path, line, name, v, text in found:
        macro, call = name, "SYS_" + re.sub("^(A|SYS)_", "", name).lower()
        if name in OTHER_NAMES or f"{path} {name}" in OTHER:
            other += 1
            continue
        if name.startswith(("A_", "SYS_")) or path in CALLS and call in arm:
            macro = call
        x, r = x86.get(macro), arm.get(macro)
        if x is None and r is None:
            unknown += 1
            if a.all:
                print(f"unknown {path}:{line} {name} = {text[:60]}")
            continue
        if v is None:
            if a.all:
                print(f"unread  {path}:{line} {name} = {text.split(chr(10))[0][:80]}")
            continue
        ok = lambda h: h is not None and (v & mask == h or v & 0xffffffff == h & 0xffffffff or -v & mask == h)
        only_x86, only_arm = path.startswith("src/arch/x86_64"), path.startswith("src/arch/aarch64")
        if macro.startswith("SYS_"):
            fits = ok(r)
        elif only_x86:
            fits = ok(x)
        else:
            fits = ok(r) and ok(x)
        if fits:
            good += 1
        elif ok(r) and not only_x86:
            split += 1
            if a.all:
                print(f"differs {path}:{line} {name}: {v:#x} is right on the Pi, the Wyse has {x if x is None else hex(x)}")
        else:
            wrong += 1
            show = lambda h: "none" if h is None else hex(h)
            print(f"WRONG   {path}:{line} {name}: {v:#x} here, {show(x)} on x86_64, {show(r)} on aarch64")
    for path, line, name, v, archs in ours:
        macro = "SYS_" + name[4:].lower()
        want = {arch: {"x86_64": x86, "aarch64": arm}[arch].get(macro) for arch in archs}
        if all(w is None for w in want.values()) or v is None:
            unknown += 1
            if a.all:
                print(f"unknown {path}:{line} {name}")
        elif all(w == v for w in want.values()):
            good += 1
        else:
            wrong += 1
            print(f"WRONG   {path}:{line} {name}: {v} here, " + ", ".join(f"{w} on {arch}" for arch, w in want.items()))
    print(f"{good} right, {wrong} wrong, {split} that differ between the boards, "
          f"{other} that mean something else, {unknown} not in the headers")
    return 1 if wrong else 0


if __name__ == "__main__":
    sys.exit(main())
