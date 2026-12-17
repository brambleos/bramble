"""Shared data for the x86_64 Linux ABI generator scripts.

The musl headers are read from the Zig installation (the one constant in
this file); every other path is relative to this file, so the scripts run
from anywhere inside the repository.

parse_body() is the single source of truth for per-call classification:
it reads the *source* of the translate() body (wyse_body.rs), so the
generated table, the generated CLASSIFY const and the doc can never
drift from the module's own code.
"""
import re

# The one machine-specific constant: zig's bundled musl headers.
ZIG_INCLUDE = "/opt/homebrew/Cellar/zig/0.17.1/lib/zig/libc/include"
X86_HEADER = ZIG_INCLUDE + "/x86_64-linux-musl/bits/syscall.h"
ARM_HEADER = ZIG_INCLUDE + "/aarch64-linux-musl/bits/syscall.h"

NR_PAT = re.compile(r"^#\s*define\s+(__NR_|SYS_)([A-Za-z0-9_]+)\s+(\d+)\s*$")

# arm64 target name for each Special variant. None means the call has no
# arm64 counterpart (x86-only state or a removed syscall).
SPECIAL_TARGET = {
    "RtSigaction": "rt_sigaction",
    "RtSigreturn": "rt_sigreturn",
    "Newfstatat": "newfstatat",
    "Fstat": "fstat",
    "EpollCtl": "epoll_ctl",
    "EpollWait": "epoll_pwait",
    "EpollPwait": "epoll_pwait",
    "EpollPwait2": "epoll_pwait2",
    "Openat2": "openat2",
    "Semctl": "semctl",
    "Getdents": "getdents64",
    "Time": "clock_gettime",
    "Gettimeofday": "clock_gettime",
    "Alarm": "setitimer",
    "Utime": "utimensat",
    "Utimes": "utimensat",
    "Futimesat": "utimensat",
    "Poll": "ppoll",
    "Select": "pselect6",
    "Dup2": "dup3",
    "FcntlGetfl": "fcntl",
    "ArchPrctl": None,
    "Iopl": None,
    "Ioperm": None,
    "ModifyLdt": None,
}

# kind codes, shared with the Rust CLASSIFY const
K_ARM, K_SPECIAL, K_NOSYS, K_ARM_COND = 0, 1, 2, 3
KIND_NAMES = {K_ARM: "Arm", K_SPECIAL: "Special",
              K_NOSYS: "NoSys", K_ARM_COND: "Arm*"}


def parse_header(path):
    d = {}
    for line in open(path):
        m = NR_PAT.match(line)
        if m:
            d[m.group(2)] = int(m.group(3))
    return d


def parse_body(text, arm_numbers):
    """Classify every x86_64 number the translate() body mentions.

    Returns {nr: (kind, target_name_or_None)}. Numbers not mentioned in
    the body (pure direct translations) are absent; the caller fills
    them in from the header common set.
    """
    out = {}
    for m in re.finditer(r"^\s*(\d+) => Call::Arm\((A_\w+),", text, re.M):
        name = m.group(2)[2:].lower()
        out[int(m.group(1))] = (K_ARM, name)
    for m in re.finditer(r"^\s*(\d+) => Call::Special\(Special::(\w+)", text, re.M):
        v = m.group(2)
        out[int(m.group(1))] = (K_SPECIAL, SPECIAL_TARGET.get(v))
    for m in re.finditer(r"^\s*(\d+)\s*\|[^=]*=> Call::NoSys", text, re.M):
        block = m.group(0)
        for nr in re.findall(r"\d+", block.split("=>")[0]):
            out[int(nr)] = (K_NOSYS, None)
    # Conditional arms: `7 => { ... }` and `72 => match a[1] { ... }`.
    for m in re.finditer(r"^\s*(\d+) => [^{\n]*\{", text, re.M):
        nr = int(m.group(1))
        block = _block(text, m.end())
        v = re.search(r"Special::(\w+)", block)
        if v:
            out[nr] = (K_ARM_COND, SPECIAL_TARGET.get(v.group(1)))
    return out


def _block(text, start):
    """Body of a brace arm, found line by line (this file uses at most
    one net brace change per line, so `} else {` is balanced). `start`
    is just past the arm's opening brace."""
    base = text[:start].count("{") - text[:start].count("}")
    depth = base
    out = []
    for line in text[start:].splitlines(True):
        depth += line.count("{") - line.count("}")
        if depth < base:  # the line that closes the arm itself
            break
        out.append(line)
    return "".join(out)


def arm_number(arm_numbers, name):
    """arm64 number for a target name; 0 when the target is absent."""
    if not name:
        return 0
    return arm_numbers.get(name, 0)


def classify_all(arm_numbers, body_path=None):
    """Full classification of all x86_64 numbers.

    Returns (x86_numbers, info): info is {nr: (kind, target_name_or_None)}.
    """
    x = parse_header(X86_HEADER)
    body = open(body_path).read() if body_path else None
    info = {}
    if body:
        info = parse_body(body, arm_numbers)
    common = set(x) & set(arm_numbers)
    for n in common:
        xn = x[n]
        if xn in info:
            continue
        kind, tgt = (K_SPECIAL, None) if n in ("fstat", "newfstatat") else (K_ARM, n)
        # fstat/newfstatat dispatch through statx on arm64; the body file
        # mentions them as Special so this branch is normally dead, kept
        # for safety if the body is not given.
        info[xn] = (kind, "statx" if kind == K_SPECIAL else n)
    only = set(x) - set(arm_numbers)
    for n in only:
        if x[n] not in info:
            raise SystemExit(f"{n} (nr {x[n]}) unclassified in the body")
    return x, info
