#!/usr/bin/env python3
"""Assemble src/arch/x86_64/linux_abi.rs from the static pieces and headers.

Run:  python3 tools/x86abi-host/scripts/wyse_gen.py
Output: src/arch/x86_64/linux_abi.rs (regenerated wholesale, never edited
by hand). The A_* target-number constants, the direct-translation table
and the CLASSIFY const are generated from the musl bits/syscall.h files
and from the translate() body (wyse_body.rs); the Call/Special enums and
the translate()/helpers are the reviewed static pieces.

Paths are relative to this file; the zig include dir is the one
machine-specific constant, in abi_data.py.
"""
import os

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.abspath(os.path.join(HERE, "..", "..", ".."))
OUT = os.path.join(REPO, "src", "arch", "x86_64", "linux_abi.rs")

import abi_data as D

x = D.parse_header(D.X86_HEADER)
a = D.parse_header(D.ARM_HEADER)
print(f"counts: x86_64={len(x)} arm64={len(a)}")
common = {n: (x[n], a[n]) for n in set(x) & set(a)}
assert len(common) == len(set(x) & set(a)), "duplicate names in a header"

# arm64 numbers referenced by name in the translate() body.
NAMES = ["clone", "dup3", "epoll_create1", "eventfd2", "faccessat",
         "fcntl", "fchmodat", "fchownat", "fanotify_init", "getpgid",
         "inotify_init1", "linkat", "mkdirat", "mknodat", "openat",
         "open_by_handle_at", "pipe2", "pselect6", "ppoll", "readlinkat",
         "renameat", "signalfd4", "symlinkat", "unlinkat"]
consts = []
for n in NAMES:
    assert n in common, f"{n} not common to both arches"
    consts.append(f"const A_{n.upper()}: u64 = {a[n]}; // {n}")

# Direct table: every common name, sorted by x86_64 number.
direct = ["",
          "/// The number table for calls that pass through unchanged: each",
          "/// defined x86_64 number maps to the arm64 number of the call of",
          "/// the same name. Generated from musl `bits/syscall.h` (Zig",
          "/// 0.17.1); the host tests re-check it against those headers.",
          "fn direct(nr: u64) -> Option<u64> {",
          "    match nr {"]
for n in sorted(common, key=lambda k: common[k][0]):
    xn, an = common[n]
    direct.append(f"        {xn} => Some({an}), // {n}")
direct += ["        _ => None,",
           "    }",
           "}",
           ""]

# CLASSIFY: generated classification of all x86_64 numbers, from the
# translate() body itself (abi_data.parse_body), so it cannot drift.
x86nr, info = D.classify_all(a, os.path.join(HERE, "wyse_body.rs"))
name_by_nr = {v: k for k, v in x86nr.items()}
lines = ["",
         "/// Generated classification of every defined x86_64 number:",
         "/// `(x86 number, kind, arm64 target number)` with kind 0 = Arm",
         "/// (direct or converted), 1 = Special, 2 = NoSys, 3 = Arm with a",
         "/// conditional fast path (may return a Special for the same call).",
         "/// The host tests use this to cross-check the documentation table.",
         "pub const CLASSIFY: &[(u64, u8, u64)] = &["]
for nr in sorted(info):
    kind, tgt = info[nr]
    an = D.arm_number(a, tgt) if kind in (D.K_ARM, D.K_ARM_COND, D.K_SPECIAL) else 0
    lines.append(f"    ({nr}, {kind}, {an}), // {name_by_nr.get(nr, '?')}")
lines += ["];", ""]

rs = "".join(open(os.path.join(HERE, "wyse_head.rs")).read().splitlines(True))
rs += "\n// arm64 syscall numbers used by the translations above, by name.\n"
rs += "\n".join(consts) + "\n"
rs += "\n".join(direct) + "\n"
rs += "\n".join(lines) + "\n"
rs += "".join(open(os.path.join(HERE, "wyse_body.rs")).read().splitlines(True))
rs += open(os.path.join(HERE, "wyse_helpers.rs")).read()

open(OUT, "w").write(rs)
print(f"OK: {OUT} ({len(rs.splitlines())} lines)")

# Report counts.
# clone is Arm (reordered); fcntl is conditional (F_GETFL special);
# neither is in the Special set below.
special_common = {"rt_sigreturn", "rt_sigaction", "fstat", "newfstatat",
                  "epoll_ctl", "epoll_pwait", "epoll_pwait2", "openat2",
                  "semctl"}
direct_arm = len(common) - len(special_common) - 2  # -2: clone, fcntl
x86_arm = {"open", "creat", "access", "pipe", "dup2", "fork", "vfork", "pause",
           "epoll_create", "eventfd", "inotify_init", "signalfd", "getpgrp",
           "chmod", "chown", "lchown", "link", "mkdir", "mknod", "symlink",
           "readlink", "rename", "rmdir", "unlink"}
x86_special = {"arch_prctl", "iopl", "ioperm", "modify_ldt", "getdents",
               "stat", "lstat", "epoll_wait", "time", "alarm", "utime",
               "utimes", "futimesat", "poll", "select"}
x86_nosys = {"_sysctl", "afs_syscall", "create_module", "epoll_ctl_old",
             "epoll_wait_old", "get_kernel_syms", "get_thread_area", "getpmsg",
             "putpmsg", "query_module", "security", "set_thread_area",
             "sysfs", "tuxcall", "uselib", "ustat", "vserver",
             "memfd_secret"}
only = set(x) - set(a)
assert x86_arm | x86_special | x86_nosys == only, \
    f"unclassified: {only - (x86_arm | x86_special | x86_nosys)}"
arm_total = direct_arm + 1 + len(x86_arm)  # +1: clone
special_total = len(special_common) + len(x86_special)
total = arm_total + special_total + len(x86_nosys) + 1  # +1: fcntl
assert total == len(x), f"{total} != {len(x)}"
print(f"report: Arm={arm_total} (direct {direct_arm} + clone + {len(x86_arm)} x86-only) Special={special_total} (common {len(special_common)} + x86-only {len(x86_special)}) NoSys={len(x86_nosys)} conditional-fcntl=1 total={len(x)}")
