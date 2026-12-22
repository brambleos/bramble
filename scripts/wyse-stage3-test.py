#!/usr/bin/env python3
"""Stage 3 gate: every C test program in user/linux/*, built for x86_64, run on
the Wyse machine, one honest line each.

The point of this gate is measurement, not approval. Stage 3 item 2 is the x86
system-call dispatch, and until it answers the calls these programs make, most of
them must FAIL - a gate that called that PASS would be worse than no gate. So a
program passes here only when it returns the exit code it returns on purpose (0, or
the marker several of them end with) and, where the program reports its own verdict,
says so; anything else is FAIL with its exit code, its first error line and, when the
kernel log has it, the first system call the dispatch refused. Every row runs the
program with the arguments its own Pi test gives it: a program typed bare answers
with its usage, and that answer says nothing about the kernel.

    python3 -I scripts/wyse-stage3-test.py --apps build/stage3-apps \
        --kernel build/wyse/bramble-wyse.img --uefi <BOOTX64.EFI> [--only chello,csock]

The stick is thrown away; QEMU is bounded by a wall clock, runs with no window,
and is killed on the way out. A program that hangs is interrupted and the run
continues with the next one; if the shell does not come back, the machine is
booted again and the remaining programs run on the new one.

Where a row blames the kernel's trap path, the row carries the pc the kernel
printed, whole, and what that pc is: the gate reads the program's own ELF symbol
table (no external tool, no disassembly) and says `image+0xOFF symbol+0xN`, plus
the system call the bytes before that pc make if they make one. Run
`--from-log build/wyse/stage3.log` to re-print those resolutions for a serial log
that was captured earlier, without booting anything; it checks the parsing and
nothing else, and says so.
"""
import bisect
import os
import re
import shutil
import signal
import socket
import socketserver
import struct
import subprocess
import sys
import tempfile
import threading
import time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
QEMU = os.environ.get("QEMU", "qemu-system-x86_64")
CODE_FD = "/opt/homebrew/share/qemu/edk2-x86_64-code.fd"
VARS_FD = "/opt/homebrew/share/qemu/edk2-i386-vars.fd"
DHCP_LEASE = "10.0.2.15"
NIC_MAC = "52:54:00:12:34:56"
BOOT_TIMEOUT = 420

ANSI = re.compile(r"\x1b\[[0-9;?]*[a-zA-Z=]")
RC = "__stage3rc"
PROMPT = re.compile(r"root@bramble:[^\n]*[#$] ?")
ERRORISH = re.compile(
    r"(?i)(not implemented|function not implemented|denied|permission|no such|cannot|"
    r"invalid argument|bad address|not supported|failed|error|refused|timed out|killed|trace)",
)
# What the kernel says when it cannot serve a call. The x86 path reports a syscall
# the dispatch has no answer for, and a program that got as far as an instruction the
# kernel has not enabled dies with the exception vector in this line.
SYSCALL = re.compile(r"(?i)(syscall[^\n]*(?:enosys|unimplemented|not implemented|refused|no answer)|sys_[a-z0-9_]+[^\n]*(?:enosys|unimplemented)|linux_abi[^\n]*)")
# The kernel's line about a program dying, in whichever shape the trap reporter
# used: `exception class 0x15`, `supervisor call on a fatal path (stale syndrome;
# the killing trap did not land)` (src/shell/app.rs), a signal name. Matched whole
# and cut nowhere near the pc: at run 4 the row was cut at 120 characters, which
# for eleven programs ate the last two digits of the pc and made a live frame look
# stale.
CRASH = re.compile(
    r"(?P<prog>\S+) crashed: (?P<what>.{0,300}?) at pc (?P<pc>0x[0-9a-f]{1,16})"
)
CRASH_VECTOR = re.compile(r"exception class (0x[0-9a-f]{1,2})")
# Where the kernel maps a packed static-pie image: USER_BASE + 0x10000, src/task.rs.
# Override with --image-at if that moves.
IMAGE_AT = 0x7F8000010000
# x86-64 syscall numbers, from musl's own x86_64 bits/syscall.h (MIT). Only the
# calls this gate's programs can be seen making; an unknown number is reported as a
# number, not guessed at.
NR = {
    0: "read", 1: "write", 2: "open", 3: "close", 4: "stat", 5: "fstat", 6: "lstat",
    7: "poll", 8: "lseek", 9: "mmap", 10: "mprotect", 11: "munmap", 12: "brk",
    13: "rt_sigaction", 14: "rt_sigprocmask", 15: "rt_sigreturn", 16: "ioctl",
    17: "pread64", 18: "pwrite64", 19: "readv", 20: "writev", 21: "access",
    22: "pipe", 23: "select", 24: "sched_yield", 26: "msync", 27: "mincore",
    28: "madvise", 29: "shmget", 30: "shmat", 31: "shmctl", 32: "dup", 33: "dup2",
    35: "nanosleep", 40: "sendfile", 41: "socket", 42: "connect", 43: "accept",
    44: "sendto", 45: "recvfrom", 46: "sendmsg", 47: "recvmsg", 48: "shutdown",
    49: "bind", 50: "listen", 51: "getsockname", 52: "getpeername", 53: "socketpair",
    54: "setsockopt", 55: "getsockopt", 56: "clone", 57: "fork", 58: "vfork",
    59: "execve", 60: "exit", 61: "wait4", 63: "uname", 64: "semget", 65: "semop",
    66: "semctl", 67: "shmdt", 68: "msgget", 69: "msgsnd", 70: "msgrcv", 72: "fcntl",
    77: "ftruncate", 78: "getdents", 82: "rename", 83: "mkdir", 84: "rmdir",
    86: "link", 87: "unlink", 88: "symlink", 89: "readlink", 90: "chmod", 91: "fchmod",
    92: "chown", 93: "fchown", 95: "umask", 96: "gettimeofday", 100: "times",
    102: "getuid", 103: "syslog", 104: "getgid", 125: "capget", 126: "capset",
    130: "rt_sigsuspend", 131: "sigaltstack", 140: "getpriority", 141: "setpriority",
    142: "sched_setparam", 143: "sched_getparam", 149: "mlock", 150: "munlock",
    157: "prctl", 158: "arch_prctl", 159: "adjtimex", 186: "gettid", 200: "tkill",
    201: "time", 202: "futex", 203: "sched_setaffinity", 204: "sched_getaffinity",
    217: "getdents64", 218: "set_tid_address", 222: "timer_create",
    226: "timer_delete", 228: "clock_gettime", 229: "clock_getres",
    230: "clock_nanosleep", 231: "exit_group", 232: "epoll_wait", 233: "epoll_ctl",
    234: "tgkill", 238: "set_mempolicy", 239: "get_mempolicy", 247: "waitid",
    253: "inotify_init", 254: "inotify_add_watch", 257: "openat", 258: "mkdirat",
    261: "futimesat", 263: "unlinkat", 264: "renameat", 266: "symlinkat",
    267: "readlinkat", 268: "fchmodat", 270: "pselect6", 271: "ppoll",
    273: "set_robust_list", 274: "get_robust_list", 281: "epoll_pwait",
    283: "timerfd_create", 288: "accept4", 289: "signalfd4", 290: "eventfd2",
    291: "epoll_create1", 292: "dup3", 293: "pipe2", 299: "recvmmsg", 302: "prlimit64",
    307: "sendmmsg", 309: "getcpu", 316: "renameat2", 318: "getrandom",
    324: "membarrier", 326: "copy_file_range", 332: "statx", 334: "rseq",
}
# What the kernel says about itself when a fault on its own path had no answer: it
# prints the vector and halts that core. It is the line that explains a program that
# never came back, so the gate has to carry it out of the log and into the row.
KERNEL_FAULT = re.compile(
    r"bramble: (?:exception \d+ err 0x[0-9a-f]+ at 0x[0-9a-f]+ \(cr2 0x[0-9a-f]+\)"
    r"|stack overflow on core \d+)"
)
VECTORS = {
    0x06: "#UD, an instruction the kernel does not enable",
    0x07: "#NM, no math emulator",
    0x0d: "#GP, general protection",
    0x0e: "#PF, page fault",
    0x10: "#MF, x87 error",
    0x11: "#AC, alignment check",
    0x13: "#CM, machine check",
    0x15: "#CP, SSE used while CR0.TS is set or CR4.OSFXSR is clear - the kernel has not enabled SSE for x86 user code",
    0x16: "#XF, SIMD floating point",
}
# What the serial stream looks like when the machine went through the firmware
# again: an x86 program that faults the kernel's own exception path can take the
# whole machine with it, and that is a different answer from a slow program.
RESET = re.compile(r"BdsDxe: starting|bramble-uefi: starting|bramble login: ")
# Either of these and the session is over: the kernel halted the core that was
# reaping this job, or the machine went back through the firmware. The login prompt
# is not here - it is part of a normal boot, and a wait must not read it as a death.
DEAD = KERNEL_FAULT.pattern + r"|BdsDxe: starting|bramble-uefi: starting"

NOISE = re.compile(r"^(net: \S+ \d+ irq|\s*$)")


class Elf:
    """Just enough ELF64 to answer `what is at this address` about a program this
    gate packed: the load segments and the symbol table, read straight out of the
    file. No subprocess and no objdump, because the gate runs on a machine whose
    PATH is not its own, and a row that loses its resolution to a missing tool is
    the bug this class exists to remove."""

    def __init__(self, path):
        with open(path, "rb") as fh:
            self.d = fh.read()
        d = self.d
        if d[:4] != b"\x7fELF" or d[4] != 2 or d[5] != 1:
            raise ValueError(f"{path}: not a little-endian ELF64")
        e_phoff, e_shoff = struct.unpack_from("<QQ", d, 0x20)
        e_phentsize, e_phnum, e_shentsize, e_shnum, e_shstrndx = struct.unpack_from("<HHHHH", d, 54)
        self.loads = []
        for i in range(e_phnum):
            o = e_phoff + i * e_phentsize
            p_type, p_flags = struct.unpack_from("<II", d, o)
            p_offset, p_vaddr, _paddr, p_filesz, p_memsz = struct.unpack_from("<QQQQQ", d, o + 8)
            if p_type == 1:
                self.loads.append((p_vaddr, p_filesz, p_memsz, p_offset, p_flags))
        self.syms = []
        for i in range(e_shnum):
            o = e_shoff + i * e_shentsize
            if struct.unpack_from("<I", d, o + 4)[0] != 2:      # SHT_SYMTAB only
                continue
            sh_off = struct.unpack_from("<Q", d, o + 24)[0]
            sh_size = struct.unpack_from("<Q", d, o + 32)[0]
            sh_link = struct.unpack_from("<I", d, o + 40)[0]
            sh_entsize = struct.unpack_from("<Q", d, o + 56)[0] or 24
            str_off = struct.unpack_from("<Q", d, e_shoff + sh_link * e_shentsize + 24)[0]
            names = d[str_off:]
            for k in range(sh_size // sh_entsize):
                so = sh_off + k * sh_entsize
                st_name, st_info, _other, st_shndx = struct.unpack_from("<IBBH", d, so)
                st_value, st_size = struct.unpack_from("<QQ", d, so + 8)
                if not st_value or st_shndx == 0 or (st_info & 0xF) not in (1, 2):
                    continue                                    # FUNC or OBJECT, no more
                end = names.find(b"\0", st_name)
                nm = names[st_name:end if end >= 0 else st_name].decode(errors="replace")
                if nm:
                    self.syms.append((st_value, st_size or 1, nm))
        self.syms.sort()
        self.vals = [s[0] for s in self.syms]

    def bytes_at(self, vaddr, n):
        """The file-backed bytes at a virtual address, as far as they exist."""
        for v, filesz, memsz, off, _flags in self.loads:
            if v <= vaddr < v + filesz:
                fo = off + (vaddr - v)
                return self.d[fo:fo + n]
        return b""

    def segment(self, vaddr):
        for v, filesz, memsz, _off, flags in self.loads:
            if v <= vaddr < v + max(memsz, filesz):
                r = "".join(c for c, bit in (("R", 4), ("W", 2), ("X", 1)) if flags & bit)
                return f"{r} PT_LOAD@{v:#x}"
        return "outside every PT_LOAD"

    def symbol(self, vaddr):
        i = bisect.bisect_right(self.vals, vaddr) - 1
        if i < 0:
            return "no symbol at or below this address"
        v, sz, nm = self.syms[i]
        if vaddr < v + sz:
            return nm if vaddr == v else f"{nm}+0x{vaddr - v:x}"
        return f"{nm}+0x{vaddr - v:x} (past its {sz}-byte extent)"

    def call_site(self, pc, back=48):
        """Name the system call whose SYSCALL returns to `pc`, or say why it cannot.

        The kernel reports the pc the task was going back to, so the two bytes before
        it are the `syscall` itself and the number sits in eax a few instructions
        earlier, as `mov $imm32,%eax` (B8 /0, the C7 C0 /0 form, or the REX wide one).
        Where the shape is not that, this says so instead of guessing."""
        here = self.bytes_at(pc - 2, 2)
        if here != b"\x0f\x05":
            return f"not a system-call return point (bytes there: {here.hex(' ') or 'nothing file-backed'})"
        head = self.bytes_at(pc - 2 - back, back)
        stop = head.rfind(b"\x0f\x05")              # an earlier SYSCALL bounds the search
        lo = stop + 1 if stop >= 0 else 0
        nr = at = None
        for i in range(len(head) - 5, lo - 1, -1):
            if head[i] == 0xB8 and i + 5 <= len(head):
                nr, at = struct.unpack_from("<i", head, i + 1)[0], i
                break
            if head[i] == 0xC7 and i + 6 <= len(head) and head[i + 1] == 0xC0 \
                    and not (0x40 <= head[i - 1] <= 0x4f if i else True):
                # C7 /0 with ModRM C0 is `mov $imm32,%eax`, but only with no REX
                # prefix in front of it: 49 C7 C0 is the same bytes moving into r8.
                nr, at = struct.unpack_from("<i", head, i + 2)[0], i
                break
            if head[i] == 0x48 and i + 7 <= len(head) and head[i + 1] == 0xC7 and head[i + 2] == 0xC0:
                nr, at = struct.unpack_from("<i", head, i + 3)[0], i
                break
        if nr is None:
            return "SYSCALL, its number set further back than this gate reads"
        gap = (len(head) - at) if at is not None else 0
        named = f"{NR.get(nr, 'unnamed')} ({nr})"
        tail = f", number loaded {gap} bytes before the call" if gap > 8 else ""
        return f"return point of {named}{tail}"


ELF_CACHE = {}


def elf_for(prog, elf_dir):
    """The ELF this gate packed as `prog.app`, by name, or None and the reason."""
    stem = prog[:-4] if prog.endswith(".app") else prog
    path = os.path.join(elf_dir, f"{stem}.stage3")
    if path not in ELF_CACHE:
        try:
            ELF_CACHE[path] = Elf(path)
        except (OSError, ValueError):
            ELF_CACHE[path] = None
    return ELF_CACHE[path]


def describe_pc(prog, pc, elf_dir, image_at):
    """`pc 0x7f80000135e5 = image+0x35e5 __init_tp+0x33 [RX PT_LOAD@0x2ed0]; ...`."""
    e = elf_for(prog, elf_dir)
    if e is None:
        return f"pc {pc:#x} (no ELF at {elf_dir} to resolve it in)"
    off = pc - image_at
    if off < 0:
        return f"pc {pc:#x} is {abs(off):#x} below the image window at {image_at:#x}"
    return (f"pc {pc:#x} = image+{off:#x} {e.symbol(off)} [{e.segment(off)}]; "
            f"{e.call_site(off)}")


class Case:
    """One program, how to run it, what it has to say to count as having run.

    `verdict` is one line or a tuple of lines the program must print to claim it
    passed, each as a plain substring of its answer. `expects` is the exit code the
    program returns on purpose: several of these programs end with a fixed non-zero
    number as their own marker, and a gate that called that a failure would be
    measuring its own assumption rather than the program. `note` is what the row says
    about itself when the command is honest but weaker than it looks, or leaves
    something behind.
    """

    def __init__(self, name, command, seconds, verdict=None, needs_net=False, note="",
                 expects=0):
        self.name = name
        self.command = command
        self.seconds = seconds
        self.verdict = verdict          # a line, or lines, the program must print
        self.needs_net = needs_net
        self.note = note
        self.expects = expects

    def verdict_lines(self):
        return (self.verdict,) if isinstance(self.verdict, str) else tuple(self.verdict or ())

    def verdict_ok(self, body):
        return all(v in body for v in self.verdict_lines())


CASES = [
    # The control. It is a shell builtin, so it exercises the login, the typing, the
    # exit-code capture and the reporting - and nothing of tab 2's. A gate that shows
    # thirty failures and a failed control is a broken gate; a gate whose control
    # passes has measured the thing it claims to measure.
    Case("shell", "echo stage3-control", 30, "stage3-control"),
    # chello ends with `return 5` (user/linux/chello/main.c), so 5 is its answer and
    # not a failure, and its last line is the read: given nothing it reports the
    # newline left over from the typed command (`read 0 bytes`), so give it a line of
    # ten characters on stdin and ask for `read 10 bytes`, the line the Pi's apps test
    # asserts. Redirection rather than typed input, because the line the gate types
    # always leaves a stray newline in front of anything typed after it.
    Case("chello", "echo hello line > /tmp/s3-stdin; chello.app one two < /tmp/s3-stdin",
         60, ("Hello from C on Bramble", "pi is about 3.1416", "malloc of 10485760 bytes",
               "read 10 bytes"), expects=5,
         note="the four lines and the exit code scripts/apps-test.py expects of chello.app; it "
              "returns 5 by design, and the read line is the stdin line it was given"),
    Case("cpath", "cpath.app", 60, "cpath ready"),
    Case("cposix", "mkdir -p /srv; echo hi > /srv/cposix-secret; cposix.app", 120, "cposix ok"),
    Case("csigchld", "csigchld.app c 4", 120),
    Case("cconc", "cconc.app group", 90),
    Case("cgsbase", "cgsbase.app", 90, "cgsbase: PASSED",
         note="a thread on every core runs with a wild GS base of its own across calls, "
              "faults, signals and alarm()"),
    Case("fileio", "fileio.app", 120),
    Case("cseccomp", "cseccomp.app", 150, "cseccomp:"),
    # The raw-ptrace self-test (user/linux/cdebug/check.c), rebuilt as cptrace. It forks
    # its own children and traces them, so it needs no permission and no network. It
    # prints one `ok ...`/`FAIL ...` line per check and a summary; a full pass is the
    # summary reading zero failed and the program returning 0. The x86 branches in
    # check.c (orig_rax at a syscall entry stop, rax at the exit stop) are what exercise
    # the kernel's x86 answer register, which trace.rs used to keep in x[0].
    Case("cptrace", "cptrace.app", 90, "ptrace checks: 0 failed"),
    # cfpu keeps known vectors in all 16 XMM registers and a non-default MXCSR and
    # x87 control word across futex sleeps, signals and core moves, and checks that
    # a new thread inherits the creator's control words.
    Case("cfpu", "cfpu.app", 150, "fpu state: all ok"),
    # cslic looks at the hand-over between slices from the receiving thread's
    # side: 200 signals to a worker that only makes system calls, with the
    # percentiles printed and every handler accounted for. A signal that is
    # delayed by seconds shows as a missing handler or as a row that times out,
    # which is what a kernel that loses the hand-over does here. The cases where
    # the thread is stopped, traced, moved or killed while a successor is posted
    # for its core cannot be asked from inside the process they test, and belong
    # in a row of their own with a server and a driver, as cattach's rows are.
    Case("cslic", "cslic.app lat 1 2 0 200", 90, "lat sent 200, handlers 200, missing 0"),
    # The hand-over bench, as a row that asks only that it runs and answers: what
    # the round trip costs is a number for the log, not a verdict a machine can
    # hold a kernel to on a shared host.
    Case("slicebench", "slicebench.app ping 4 500 200", 120, "slicebench: ping"),
    Case("slicebench", "slicebench.app spin 4 400", 120, "slicebench: spin"),
    Case("cflags", "cflags.app", 150, "flags: all ok",
         note="every flag a program can set, held over timer ticks on four cores; a "
              "floating-point comparison that is interrupted before its branch; and copies "
              "from the end into memory that is touched for the first time, where the kernel "
              "answers a page fault while the direction flag is set"),
    Case("cabi", "cabi.app", 120, "abi: all ok",
         note="the numbers and structures a program and the kernel agree on, asked for with "
              "the bare system calls: vectors of IOV_MAX pieces, the smallest signal stack, the "
              "old calls only this processor has (getpgrp, time, utime, select, alarm), what a "
              "descriptor opened one way refuses, the state /proc shows for a process that "
              "waits, and the notes of a core file"),
    # A tracer in one process group and its tracee in another, which is what `strace -p` and
    # `gdb -p` from a second shell are: threads, single steps, forks, and the refusals.
    # A command that has ended does not take along what it started: not a child in its own
    # session, and not a daemon that has yet to call setsid.
    Case("cleave", "cleave.app --orphan /tmp/lo; cleave.app --nohup /tmp/ln; cleave.app --double /tmp/ld; cleave.app --check /tmp/lo /tmp/ln /tmp/ld", 60, "leave checks: 0 failed"),
    Case("cacross", "cacross.app", 180, "across checks: 0 failed"),
    Case("cacross", "cacross.app --serve /tmp/ax; cacross.app --trace /tmp/ax", 180, "across checks: 0 failed"),
    Case("cjail", "cacross.app --serve /tmp/jx; cjail.app --jail /tmp/jx1", 120, "across checks: 0 failed"),
    # What a peek costs inside one group, and across two.
    Case("cattach", "cattach.app --timed-self /tmp/tm0.txt; cattach.app --timed /tmp/tm0.txt", 120, "cross group"),
    Case("cattach", "cattach.app --suite", 300, "attach checks: 0 failed"),
    Case("cattach", "cattach.app --seize", 120, "attach checks: 0 failed"),
    Case("cattach", "cattach.app --death", 120, "when the tracer dies the tracee runs on"),
    Case("cattach", "cattach.app --exitkill", 120, "attach checks: 0 failed"),
    Case("cattach", "cattach.app --exitkill2; cattach.app --alive $(cat /tmp/cattach-xk.txt.pid); rm -f /tmp/cattach-xk.txt*", 120, "died with the tracer"),
    Case("cattach", "cattach.app --killed", 120, "the parent is told the tracee died"),
    # Two commands, two groups: root may, an ordinary user may not take a root process,
    # and an ordinary user may take his own. `setreuid` is not one of this kernel's x86
    # numbers, so the id change is `sudo -u`, as elsewhere in this gate.
    Case("cattach",
         "cattach.app --serve /tmp/ta.txt; ls -l /tmp/ta.txt.pid; sleep 3; ls -l /tmp/ta.txt.pid; cat /tmp/ta.txt; cattach.app --attach $(cat /tmp/ta.txt.pid) --file /tmp/ta.txt --expect-ok",
         120, "attach checks: 0 failed"),
    Case("cattach",
         "printf 'testpass1\\ntestpass1\\n' | adduser tester; cattach.app --serve /tmp/tb.txt; sudo -u tester cattach.app --attach $(cat /tmp/tb.txt.pid) --file /tmp/tb.txt --expect-deny",
         150, "an ordinary user is refused a root process"),
    Case("cattach",
         "printf 'testpass1\\ntestpass1\\n' | adduser tester; sudo -u tester cattach.app --serve /tmp/tc.txt; sudo -u tester cattach.app --attach $(cat /tmp/tc.txt.pid) --file /tmp/tc.txt --expect-ok",
         150, "attach checks: 0 failed"),
    # The real debuggers, run by the shell (an app may not exec another app): a backtrace
    # and a detach from gdb, and a transcript from strace, against a target in a group of
    # its own that has to be found working afterwards.
    # What a refused caller may not do. A seize with PTRACE_O_EXITKILL that was said no
    # to must not be a promise the kernel keeps later, and a stranger throwing requests
    # at a tracee must not disturb the tracer that holds it: the guard traces as root and
    # reports what it saw, and the stranger (uid 1000) sends a thousand requests.
    Case("cattach",
         "cattach.app --serve /tmp/px.txt; printf 'testpass1\\ntestpass1\\n' | adduser tester; sudo -u tester cattach.app --poison $(cat /tmp/px.txt.pid); cattach.app --alive $(cat /tmp/px.txt.pid) /tmp/px.txt",
         150, "the target kept working after its tracer went"),
    Case("cattach",
         "cattach.app --serve /tmp/te.txt; cattach.app --guard /tmp/te.txt /tmp/te.guard; printf 'testpass1\\ntestpass1\\n' | adduser tester; sudo -u tester cattach.app --steal $(cat /tmp/te.txt.pid) /tmp/te.txt; sleep 16; cat /tmp/te.guard",
         240, "guard: 0 wrong peeks, 0 heartbeats lost"),
    Case("cattach", "cattach.app --serve /tmp/tw.txt; cattach.app --peek-signal $(cat /tmp/tw.txt.pid) /tmp/tw.txt", 180, "a peek interrupted by a signal does not lend its answer to the next"),
    Case("strace", "cattach.app --serve-sleepy /tmp/st1.txt; strace.app -p $(cat /tmp/st1.txt.pid) -tt -o /tmp/st1.tr; tail -8 /tmp/st1.tr", 180, "nanosleep"),
    Case("strace", "cattach.app --serve-brief /tmp/st2.txt; strace.app -p $(cat /tmp/st2.txt.pid) -tt -o /tmp/st2.tr; tail -8 /tmp/st2.tr", 180, "getpid("),
    Case("gdb", "cattach.app --serve /tmp/gd1.txt; gdb.app -p $(cat /tmp/gd1.txt.pid) -batch -ex bt -ex detach; cattach.app --alive $(cat /tmp/gd1.txt.pid) /tmp/gd1.txt", 240, "the target kept working after its tracer went"),
    Case("gdb", "cattach.app --serve-brief /tmp/gd2.txt; gdb.app -p $(cat /tmp/gd2.txt.pid) -batch -ex bt -ex detach", 240, "#0"),
    Case("cattach", "cattach.app --timed-self /tmp/tm9.txt; cattach.app --timed /tmp/tm9.txt", 120, "cross group"),
    Case("cpi", "cpi.app calls", 90, "cpi: all ok",
         note="what FUTEX_LOCK_PI, FUTEX_TRYLOCK_PI and FUTEX_UNLOCK_PI answer, and "
              "what pthread_mutexattr_setprotocol(PTHREAD_PRIO_INHERIT) gets"),
    Case("cpi", "cpi.app wait", 90, "cpi: all ok",
         note="the waiters bit, an absolute realtime time-out, EBUSY, EPERM, a signal "
              "that leaves the wait going, a stray wake, and an unlock that picks the "
              "better-ranked of two waiters"),
    Case("cpi", "cpi.app dead", 120, "cpi: all ok",
         note="a lock left by a thread that died: EOWNERDEAD over the robust list, a "
              "hand-over marked with the death, and ESRCH for a dead owner"),
    Case("cpi", "cpi.app shared", 90, "cpi: all ok",
         note="a shared word locked by another program, and a ring of two locks"),
    Case("cpi", "cpi.app cost", 120, "cpi: cost of",
         note="10000 wait-and-wake round trips of an ordinary private futex, the number "
              "the wait path is measured by"),
    Case("cpi", "cpi.app inversion", 300, "cpi: all ok",
         note="twelve busy threads beside a low holder and a real-time waiter: the "
              "ordinary mutex against the lending one, five rounds each, medians, "
              "the lending one at least twice as fast"),
    Case("cpi", "cpi.app f1", 120, "cpi: all ok",
         note="what a thread is lent is not its own: H waits for A held by M who waits "
              "for B held by L; when H gives up, L is lent only M's own standing"),
    Case("cpi", "cpi.app share", 120, "cpi: all ok",
         note="while a lock is lent something for a second, a thread at nice 5 beside "
              "one at nice 0 keeps its share within 20% of what it gets without"),
    Case("cpi", "cpi.app cross", 120, "cpi: all ok",
         note="a shared lock held by a thread of another program that ends: the waiter "
              "is given it, with the mark of the death"),
    Case("cpi", "cpi.app stale", 120, "cpi: all ok",
         note="a lock taken through the kernel and given back leaves nothing behind: a "
              "waiter behind a take the program made itself is served, not refused"),
    Case("cpi", "cpi.app exec", 120, "cpi: all ok",
         note="a shared lock held by a sibling over an execve: the waiter is given it, "
              "with the mark of the death"),
    Case("cpi", "cpi.app contend", 120, "cpi: all ok",
         note="one contend with 200 threads waiting on the lock: the serving of the "
              "queue divided by the number of waiters"),
    Case("cpi", "cpi.app race", 300, "cpi: all ok",
         note="20000 times the holder lets go in its own words just as the kernel puts "
              "the other thread to sleep, and nobody is lost"),
    Case("csockopt", "csockopt.app", 60, ", 0 failed"),
    # Group membership: joins and leaves, who is owed a copy of what is sent to a group, and
    # the four options of each family that decide it. The program's own line ends the same way
    # csockopt's does.
    Case("cmulticast", "cmulticast.app", 90, ", 0 failed", needs_net=True),
    Case("csock", "csock.app 10.0.2.2 {tcp} {udp}", 90, "csock ok", needs_net=True),
    # cnet6 answers with `cnet6 ok` when everything worked; the `cnet6:` prefix belongs to
    # its error lines, so asking for that asked for a failure. It ran clean at 10:36 and was
    # marked FAIL for wanting the wrong word.
    Case("cnet6", "cnet6.app ping -c 2 10.0.2.2", 60, "cnet6 ok", needs_net=True),
    Case("smpthreads", "smpthreads.app bench 4 1500 0", 120),
    Case("smpstress", "smpstress.app 5", 90, "smpstress:"),
    Case("cipc", "cipc.app", 90),
    Case("cread", "echo stage3 > /tmp/stage3-read; cread.app /tmp/stage3-read", 60,
         "cread: read"),
    Case("cfiles", "cfiles.app", 60,
         ("created the folder", "read 2 lines", "listed 1 entries", "metadata length 23",
          "removed everything", "missing file gives ENOENT"), expects=8,
         note="the six lines and the exit code scripts/apps-test.py expects of cfiles.app: it "
              "returns 8 whatever happens, as chello returns 5, and it mkdirs in its home folder, "
              "so the gate packs it with the home permission, as test-apps does"),
    # The rows below this one run a named case of the program rather than the bare
    # name. Typed bare, a program that takes arguments answers with its usage and exits
    # 2, which is the harness failing to ask the question rather than the kernel
    # refusing an answer, so each now runs the case its own Pi gate runs, with the
    # files it needs made in the command. Scratch files go under /tmp, which the kernel
    # lets any program write, and no row removes one afterwards: the removal would be
    # the command whose exit code the row reports.
    Case("cgrow", "cgrow.app write /tmp/s3-grow.bin 4 11; cgrow.app sum /tmp/s3-grow.bin 4 11",
         90, ("wrote /tmp/s3-grow.bin", "same /tmp/s3-grow.bin"),
         note="4 MiB written and read back with the same checksum"),
    Case("pcache", "pcache.app live /tmp/s3-live", 90, "pcache live: all ok",
         note="the `live` case: pwrite, mappings, truncate and unlink while mapped"),
    Case("cstore", "cstore.app unlinked /tmp", 90, "cstore unlinked /tmp: all ok",
         note="unlinked open files on ramfs; the Pi case also runs it on four file systems"),
    # Run as its default `root` mode. `nonroot` was tried at 11:04, as asked, and cannot work 
    # here: this session is root, so its first two checks answer BAD, and the third expects 
    # `reboot(RB_AUTOBOOT)` to answer EPERM — which a root package does not get, so the row 
    # printed "Shutting down." and the remaining 88 s of its budget went waiting for a 
    # console that had gone. The Pi runs `cadmin nonroot` under `sudo -u tester` 
    # (scripts/admin-test.py:126), which needs a second user this image does not carry. The 
    # root mode at 10:36 came back rc 1 with ten `umount2` BAD lines and left the machine 
    # alone, so that is the row: it fails on the kernel's answers, which is what a row is for. 
    Case("cadmin", "cadmin.app", 90),
    Case("ckgaps", "ckgaps.app signalfd", 90, "ckgaps signalfd: all ok",
         note="the signalfd case; `loop` would want a peer and `home` another user"),
    Case("osstone", "osstone.app -r 44100 -c 1 1000 0.4", 120, "osstone: done",
         note="/dev/dsp and /dev/mixer are open on this board: the OSS shim and the "
              "mixer are built for wyse, so the tone is mixed and counted here, and "
              "with an HD Audio controller on the machine it goes out of that stream "
              "as well. Hearing it is not this row's job: the captured-WAV check "
              "scripts/oss-test.py runs on the Pi belongs to "
              "scripts/wyse-hda-test.py --wav --tone, not to this row"),
    Case("clatency", "clatency.app", 90),
    Case("swaptest", "swaptest.app touch 10", 150, "touch: all ok",
         note="10% of RAM touched and checked twice; the Pi case is 150% with swap on"),
    Case("swappress", "swappress.app touch 64 99", 240, "touch 99: all ok",
         note="needs --stack 8M: it allocas a 6 MiB frame before it reads argv, so at "
              "the 64 KiB default it died in its own prologue. The touch case, the "
              "shape the Pi's own pressure test finishes with; `jit` would want the "
              "jit permission and swap on, and `hog` wants to be killed"),
    Case("tzc", "tzc.app", 90),
    Case("termfile", "termfile.app -d s3 /tmp/s3-term.txt", 90, "termfile: s3 running as pid",
         note="-d detaches: the parent reports the child and exits 0, and the child "
              "sleeps on until the machine reboots; nothing in the shell can kill it"),
    Case("fwatch", "mkdir -p /tmp/s3-watch; fwatch.app -t 1 /tmp/s3-watch", 90,
         "Watches established.", expects=2,
         note="inotify init, add_watch and poll, timed out with 2 as the Pi case "
              "asserts; an event needs a second writer, which this row cannot be"),
    Case("netstall", "netstall.app ops /tmp", 90, "ops: all steps passed", needs_net=True,
         note="the ops case on ramfs; the Pi test runs it against a mounted NFS or "
              "SMB volume at /Volumes/private with a 20 MB file, which no volume "
              "here"),
    Case("fwtest", "fwtest.app connect 10.0.2.2 {tcp}; fwtest.app udp 10.0.2.2 {udp}", 90,
         ("fwtest: 10.0.2.2 port", " open", "reply: pong"), needs_net=True,
         note="connects out to this gate's own peer servers; the Pi case also "
              "listens with `serve` and has the host port-forward in and through a "
              "firewall, which needs a second party and pfctl"),
    Case("cpty", "cpty.app", 120, "cpty ok",
         note="packed with accounts and shell, the way test-apps packs it"),
    Case("manpty", "manpty.app 'list directory contents' ls", 120, "manpty ok",
         note="execs /bin/man (the mandoc port) and pages the ls page through less; "
              "the test-stage3 target packs both from the x86 port build and puts "
              "the docs man pages and the makewhatis index on the root"),
    Case("cvdso", "cvdso.app 20000", 90),
    Case("cepoll", "cepoll.app", 60, "cepoll: all ok",
         note="eight calls that write an answer (epoll_wait, epoll_pwait, poll, read, readv, "
              "recvmsg, getdents64, stat) into the end of a page the program never touched, "
              "next to a PROT_NONE page"),
    Case("ctimerfd", "ctimerfd.app", 60, "ctimerfd: all ok",
         note="waits on a timerfd (epoll_wait, poll, read) end when it runs out or is set "
              "anew by another thread, and are not run again while 4000 other timers are set"),
    Case("csigwait", "csigwait.app", 240, "csigwait: all ok",
         note="fifteen waits (epoll_wait, epoll_pwait, poll, ppoll, select, pselect, "
              "nanosleep, read, a blocking waitpid, two signalfd reads, a five-child reaping "
              "loop and a one-byte pipe write standing in for a PostgreSQL latch) and what the "
              "flags of a handler mean (SA_NOCLDSTOP, SA_RESETHAND, SA_NODEFER), the signal "
              "waits run with and without SA_RESTART and must wake for a signal that has a "
              "handler or for that write; every check has its own 5 s limit, so a wait that "
              "never wakes fails its row instead of hanging the gate"),
    # The process descriptor and the time a process has spent. Both were answered
    # ENOSYS on this board, and `getrusage` is answered ENOSYS for a window app on
    # every board, so these rows check the answers of calls rather than timings: a
    # gate that compared `ru_utime` to a wall clock would fail on a busy host.
    Case("cpidfd", "cpidfd.app self", 90, ("cpidfd: self alive ok", "cpidfd: all ok"),
         note="pidfd_open of the running program, polled while it lives; the "
              "descriptor is not readable and not writable, a flag the kernel "
              "does not implement is refused rather than ignored, and a process "
              "that is not there is ESRCH"),
    Case("cpidfd", "cpidfd.app poll", 90, ("cpidfd: alive is not readable ok",
                                           "cpidfd: blocking poll wakes on the end ok",
                                           "cpidfd: zombie is readable ok",
                                           "cpidfd: still readable once waited for ok",
                                           "cpidfd: waiting poll keeps waiting ok",
                                           "cpidfd: all ok"),
         note="five claims about poll: a live process is not readable, a "
              "blocking poll returns within the child's own 400 ms rather than "
              "its 3000 ms timeout (so it was the end that woke it, and the row "
              "measures that), the descriptor is readable while the process is "
              "a zombie and still afterwards, and a poll of a process that goes "
              "on living sits for its whole timeout. This is the row that would "
              "hang if ending a process did not wake its waiters"),
    Case("cpidfd", "cpidfd.app signal", 90, ("cpidfd: signal delivered ok",
                                             "cpidfd: child caught it ok",
                                             "cpidfd: gone after reaping ok",
                                             "cpidfd: ended is readable ok",
                                             "cpidfd: never writable ok",
                                             "cpidfd: all ok"),
         note="pidfd_send_signal of SIGUSR1 to a child waiting for it, and the "
              "same descriptor after the child is reaped, which has to answer "
              "ESRCH: the descriptor belongs to the process, not to the number. "
              "A number that comes round again is not reproducible on a real "
              "kernel, so the check is that a descriptor whose process is gone "
              "carries no signal at all, which is the same guarantee"),
    # The login-item commands, answered by the same code the Pi answers with. The
    # item these rows add is `clogin.app`: the same program as `cpidfd.app`, packed
    # a second time as an app with windows, which is what a login item has to be
    # (src/shell/gui_jobs.rs). Apps live under /Applications in a running machine.
    Case("cpidfd", "echo -n 'refusals '; ctl loginitems | grep -c 'not yet'; "
                   "echo -n 'offered '; ctl loginitems | grep -c '/Applications/clogin.app' || true",
         60, ("refusals 0", "offered 1"),
         note="what may open at login, which on this board used to be one line saying "
              "that nothing opens at login at all. The first count is that refusal, "
              "which must not be there; the second is the app offered as a login item, "
              "which is a line of its own in the same answer"),
    Case("cpidfd", "ctl loginitem add /Applications/clogin.app; ctl loginitem add "
                   "/Applications/clogin.app; ctl loginitems | grep '^item'; ctl loginitem "
                   "remove /Applications/clogin.app; "
                   "printf 'items left %s\\n' \"$(ctl loginitems | grep -c '^item')\"",
         60, ("login items: root opens /Applications/clogin.app at login",
              "item\t/Applications/clogin.app\tClogin",
              "login items: root no longer opens /Applications/clogin.app at login",
              "items left 0"),
         note="add, add again (which must not write a second file, so the list line "
              "below is one line and not two), remove, and how many items are left "
              "after it. The last count is printed with `printf` rather than left as "
              "a bare `grep -c`, because a grep of nothing exits 1 and would be the "
              "row's answer instead of the remove's"),
    Case("cpidfd", "ctl loginitem add /Applications/not-here.app", 60,
         "/Applications/not-here.app is not there", expects=1,
         note="a login item for an app that is not in the machine is refused when it is "
              "asked for, and the answer is an error: nothing is written down that could "
              "never be run. The exit code is the refusal"),
    Case("clogin", "rm -f /tmp/cpidfd-opened.txt; clogin.app mark /tmp/cpidfd-opened.txt; "
                   "sleep 3; cat /tmp/cpidfd-opened.txt", 90, "mark",
         note="an app bundle with windows, started from the command line, which is "
              "where the x86 build used to answer ENOSYS: the shell opens it as a "
              "window app, it writes what it was told to write and ends, and the "
              "three second wait is the command line catching up with an app that "
              "starts asynchronously"),
    Case("cpidfd", "cpidfd.app waitid", 90, ("cpidfd: waitid reaps through the descriptor ok",
                                              "cpidfd: readable once waited for ok",
                                              "cpidfd: signalling it after the wait ok",
                                              "cpidfd: all ok"),
         note="`waitid(P_PIDFD, fd, ...)`, which is how glib watches children and "
              "what webkern's own check does (user/linux/webkern/spawn.c): the "
              "descriptor is the only thing the caller holds, so the answer names "
              "the process and carries its exit status, and the same descriptor "
              "afterwards is readable and refuses to signal"),
    Case("cpidfd", "cpidfd.app race 500", 240, ("cpidfd: no wake lost ok", "cpidfd: all ok"),
         note="five hundred children that end the moment they are made, each one opened "
              "as a descriptor and polled with two seconds to spare. The kernel looks a "
              "process up and then places the handle where an ending can reach it, and a "
              "child can end between those two acts; if the second look did not ring the "
              "descriptor, some one of these five hundred would sit unreadable until its "
              "timeout, and the line says how many did"),
    Case("cpidfd", "cpidfd.app rusage", 120, ("cpidfd: rusage answers ok",
                                              "cpidfd: own time counted ok",
                                              "cpidfd: who refused ok",
                                              "cpidfd: all ok"),
         note="getrusage of itself and of its children after both have spun. "
              "The claim is that the call answers and reports time for the "
              "process that asked, not a particular number: the child's time is "
              "kept as the kernel's own record has it"),
    # The four ways a program reaches the loader, and the refusal each must give
    # when it was packed for the other machine. `wrongarch.app` is a real aarch64
    # program packed before the `arch` key existed, so its manifest carries no key
    # and the machine reads it as aarch64; `wrongarch-elf` is the same program as a
    # bare ELF file; `wrongarch-win.app` is an app with windows (the login-item
    # shape); `wrongarch.pkg` is a package whose manifest names aarch64. Each row
    # is the refusal, the exit status, and nothing started: the .app and the ELF are
    # refused by the loader with one line and status 126, the package at install,
    # the login item when it is asked for.
    Case("arch", "/Applications/wrongarch.app", 60,
         "cannot run this program: it is packed for arm64 (aarch64), and this Bramble runs x86_64 (amd64)",
         expects=126,
         note="the .app file: a packed program of the other architecture, started by "
              "name from the command line. The loader refuses it before any instruction "
              "is mapped, so the machine does not crash, and the shell answers 126"),
    Case("arch", "/Applications/wrongarch-elf", 60,
         "cannot run this ELF program: it is not built for x86_64 (amd64)",
         expects=126,
         note="the plain ELF file: the same aarch64 program as a bare ELF, which the "
              "loader reads by its e_machine header and refuses with the ELF wording, "
              "status 126, nothing started"),
    Case("arch", "pkg install /Applications/wrongarch.pkg", 90,
         "wrongarch is for aarch64 machines; this one is x86_64", expects=1,
         note="the package: a files package whose manifest names aarch64. pkg refuses it "
              "at install, before a single file is laid down, and the answer is an error"),
    Case("arch", "ctl loginitem add /Applications/wrongarch-win.app", 60,
         "cannot become a login item: it is packed for arm64 (aarch64)", expects=1,
         note="the login item: an app with windows that this machine cannot start. It is "
              "refused when it is asked for, so no plist is written that could never run "
              "at login; the refusal names the machine the app was packed for"),
    Case("arch", "ctl loginitem add /Applications/clogin.app; ctl loginitem remove "
                 "/Applications/clogin.app; printf 'items left %s\\n' \"$(ctl loginitems "
                 "| grep -c '^item')\"",
         60, ("login items: root opens /Applications/clogin.app at login",
              "login items: root no longer opens /Applications/clogin.app at login",
              "items left 0"),
         note="the refusal's counterpart: clogin.app is the same program packed for this "
              "machine, so the check lets it in and takes it out again. Without this row "
              "a check that refused every app would still pass the four above"),
    # ---- Stage 3 rows for everything that lists disks and volumes (fleet/ai-disk-rows.md) ----
    # Item 2: every listing command runs while files are held open, one on the boot volume
    # and one on the store (here the same bramblefs volume, at two places of it) and one on
    # the stick's FAT volume. `cattach.app --serve PATH` is the shell line that holds: it
    # double-forks a tracee into its own session, the tracee opens PATH and keeps writing a
    # heartbeat to it for thirty seconds, and it outlives the serve, so the file stays open
    # and held while the command after the semicolons runs. The verdicts are the answers
    # themselves: the stick is in the list, the sizes are the stick's, and the volume the
    # system uses is called out as the one it started from.
    Case("rows-df",
         "rm -f /chold-boot /chold-boot.pid /root/chold-store /root/chold-store.pid /Packages/chold-fat /Packages/chold-fat.pid; touch /chold-boot /root/chold-store /Packages/chold-fat;"
         " cattach.app --serve /chold-boot; cattach.app --serve /root/chold-store; cattach.app --serve /Packages/chold-fat;"
         " df > /tmp/rows-df.out; a=$(grep -c '^usb0-1' /tmp/rows-df.out); b=$(grep -c '522208.* /Packages$' /tmp/rows-df.out);"
         " c=$(grep -c '^usb0-1.* /$' /tmp/rows-df.out); [ \"$a\" -eq 2 ] && [ \"$b\" -eq 1 ] && [ \"$c\" -eq 1 ]"
         " && echo held-listing checks: 0 failed || echo held-listing checks: failed",
         60, "held-listing checks: 0 failed",
         note="with files held open: both volumes of the stick are in the listing, on their own points, and the store volume at its own 522208 1K-block size; "
              "the system volume's size is built into the stick, so the row asserts its presence, not its number"),
    Case("rows-lsblk",
         "rm -f /chold-boot /chold-boot.pid /root/chold-store /root/chold-store.pid /Packages/chold-fat /Packages/chold-fat.pid; touch /chold-boot /root/chold-store /Packages/chold-fat;"
         " cattach.app --serve /chold-boot; cattach.app --serve /root/chold-store; cattach.app --serve /Packages/chold-fat; lsblk",
         60, ("usb0-1", "512M", "QEMU QEMU HARDDISK"),
         note="with files held open: the stick is in the device list at its own size"),
    Case("rows-lsblk-b",
         "rm -f /chold-boot /chold-boot.pid /root/chold-store /root/chold-store.pid /Packages/chold-fat /Packages/chold-fat.pid; touch /chold-boot /root/chold-store /Packages/chold-fat;"
         " cattach.app --serve /chold-boot; cattach.app --serve /root/chold-store; cattach.app --serve /Packages/chold-fat; lsblk -b",
         60, "536870912",
         note="with files held open: the stick's size in bytes"),
    Case("rows-mount",
         "rm -f /chold-boot /chold-boot.pid /root/chold-store /root/chold-store.pid /Packages/chold-fat /Packages/chold-fat.pid; touch /chold-boot /root/chold-store /Packages/chold-fat;"
         " cattach.app --serve /chold-boot; cattach.app --serve /root/chold-store; cattach.app --serve /Packages/chold-fat; mount",
         60, ("/dev/usb0-1 on / (bramblefs, local)", "/dev/usb0-1 on /Packages (vfat, local)"),
         note="with files held open: both of the stick's volumes are mounted, on their own points"),
    Case("rows-proc-mounts",
         "rm -f /chold-boot /chold-boot.pid /root/chold-store /root/chold-store.pid /Packages/chold-fat /Packages/chold-fat.pid; touch /chold-boot /root/chold-store /Packages/chold-fat;"
         " cattach.app --serve /chold-boot; cattach.app --serve /root/chold-store; cattach.app --serve /Packages/chold-fat; cat /proc/mounts",
         60, ("usb0-1 / bramblefs rw,label=Bramble 0 0", "usb0-1 /Packages vfat rw,label=BRAMBLE 0 0"),
         note="with files held open: /proc/mounts names both volumes with their labels"),
    Case("rows-install-l",
         "rm -f /chold-boot /chold-boot.pid /root/chold-store /root/chold-store.pid /Packages/chold-fat /Packages/chold-fat.pid; touch /chold-boot /root/chold-store /Packages/chold-fat;"
         " cattach.app --serve /chold-boot; cattach.app --serve /root/chold-store; cattach.app --serve /Packages/chold-fat; install -l",
         90, ("usb0-1", "536.9 MB", "this is the volume the computer started from"),
         note="with files held open this is the December 17 shape: a held file on a mounted "
              "volume while install lists the disks. The refusal is the in-use mark: the only "
              "disk here is the boot volume, and the verdict order asks that before a held file "
              "could speak, so the sentence is what a held volume says on this stick"),
    Case("rows-ctl-disks",
         "rm -f /chold-boot /chold-boot.pid /root/chold-store /root/chold-store.pid /Packages/chold-fat /Packages/chold-fat.pid; touch /chold-boot /root/chold-store /Packages/chold-fat;"
         " cattach.app --serve /chold-boot; cattach.app --serve /root/chold-store; cattach.app --serve /Packages/chold-fat; ctl disks",
         60, ("disk\t1\tusb0-1", "Bramble\t/\tusb0-1", "BRAMBLE\t/Packages\tusb0-1"),
         note="with files held open: the disk and both of its volumes, with their mount points"),
    Case("rows-ctl-install-ep",
         "rm -f /chold-boot /chold-boot.pid /root/chold-store /root/chold-store.pid /Packages/chold-fat /Packages/chold-fat.pid; touch /chold-boot /root/chold-store /Packages/chold-fat;"
         " cattach.app --serve /chold-boot; cattach.app --serve /Packages/chold-fat; ctl install eraseplan 1 fat32 DATA",
         60, ("size\t536870912", "this is the volume the computer started from"), expects=1,
         note="with files held open: the erase plan for the boot disk answers with the disk's own size and the in-use mark, and writes nothing; the plan is what the -e form shows before a confirmation"),
    Case("rows-install-list",
         "rm -f /chold-boot /chold-boot.pid /root/chold-store /root/chold-store.pid /Packages/chold-fat /Packages/chold-fat.pid; touch /chold-boot /root/chold-store /Packages/chold-fat;"
         " cattach.app --serve /chold-boot; cattach.app --serve /Packages/chold-fat; ctl install list",
         60, ("usb0-1", "this is the volume the computer started from"),
         note="the word form of the list through the ctl side, with files held open: the stick is in the list, and the boot volume carries the in-use mark; "
              "the console's install does not take the word - it is a ctl verb"),
    Case("rows-install-status",
         "install status",
         60, ("phase\tready",),
         note="no install in flight: the status answers with its ready phase and its zero counters, which is the answer a quiet machine gives"),
    Case("rows-swapctl",
         "rm -f /chold-boot /chold-boot.pid /root/chold-store /root/chold-store.pid /Packages/chold-fat /Packages/chold-fat.pid; touch /chold-boot /root/chold-store /Packages/chold-fat;"
         " cattach.app --serve /chold-boot; cattach.app --serve /root/chold-store; cattach.app --serve /Packages/chold-fat; swapctl",
         60, "Device",
         note="with files held open: the header only, because nothing here is swapped on"),
    # Item 3: the same questions from an ordinary account. What the kernel may not show is
    # refused with a sentence; what it may show comes back the same as it does to root, and
    # no question here crashes. The account is made with the same line the cattach rows use.
    Case("rows-user-ensure", "printf 'testpass1\\ntestpass1\\n' | adduser tester; sudo -u tester true", 30,
         "tester",
         note="the ordinary account the next rows ask as, the same line the cattach rows use; "
              "a repeated gate finds it already made and adduser says so, and the sudo -u "
              "tester true at the end is what proves the account answers"),
    Case("rows-u-df",
         "sudo -u tester df > /tmp/rows-u-df.out; a=$(grep -c '^usb0-1' /tmp/rows-u-df.out); b=$(grep -c '522208.* /Packages$' /tmp/rows-u-df.out);"
         " c=$(grep -c '^usb0-1.* /$' /tmp/rows-u-df.out); [ \"$a\" -eq 2 ] && [ \"$b\" -eq 1 ] && [ \"$c\" -eq 1 ]"
         " && echo u-held-listing checks: 0 failed || echo u-held-listing checks: failed",
         60, "u-held-listing checks: 0 failed",
         note="an ordinary account reads the listing: the same two volumes, on their own points, at the store's own size"),
    Case("rows-u-lsblk", "sudo -u tester lsblk", 30, ("usb0-1", "512M"),
         note="an ordinary account reads the device list"),
    Case("rows-u-mount", "sudo -u tester mount", 30,
         ("/dev/usb0-1 on / (bramblefs, local)", "/dev/usb0-1 on /Packages (vfat, local)"),
         note="an ordinary account reads the mount table"),
    Case("rows-u-proc-mounts", "sudo -u tester cat /proc/mounts", 30,
         ("usb0-1 / bramblefs rw,label=Bramble 0 0", "usb0-1 /Packages vfat rw,label=BRAMBLE 0 0"),
         note="an ordinary account reads /proc/mounts"),
    Case("rows-u-install-l", "sudo -u tester install -l", 60,
         ("usb0-1", "this is the volume the computer started from"),
         note="an ordinary account lists the disks: the stick is there, and the boot volume is "
              "refused with the same sentence root gets"),
    Case("rows-u-ctl-ep",
         "sudo -u tester ctl install eraseplan 1 fat32 DATA",
         60, ("this is the volume the computer started from",), expects=1,
         note="an ordinary account asks for the erase plan of the boot disk: the same refusal sentence root gets, no crash"),
    Case("rows-u-swapctl", "sudo -u tester swapctl", 30, "Device",
         note="an ordinary account lists swap: the header only, nothing crashed"),
    # Item 4: the wrong and the damaged. Every one of these is refused before it can write,
    # and the group proves it from inside the guest, where the raw disk is not readable: the
    # guest carries no block device nodes, and the QEMU drive is snapshot=on, so the host's
    # image cannot be the comparison. The baseline and the after line list the stick's own
    # volumes from inside and compare: if any of these had written, the FAT listing or the
    # package checksum would have changed.
    Case("rows-dmg-baseline",
         "rm -f /chold-boot /chold-boot.pid /root/chold-store /root/chold-store.pid /Packages/chold-fat /Packages/chold-fat.pid /Packages/chold-fat2 /Packages/chold-fat2.pid;"
         " md5sum /Packages/wyse-usr.list > /tmp/s3-dmg-before.md5;"
         " ls -l /Packages > /tmp/s3-dmg-before-ls;"
         " ls -l / > /tmp/s3-dmg-before-root;"
         " echo baseline taken",
         60, "baseline taken",
         note="the held-file scratch is removed first, so the before and the after list the "
              "same names; the gate's QEMU drive is snapshot=on and the guest has no block "
              "device nodes, so the stick's volumes, read from inside, are the comparison"),
    Case("rows-dmg-nodisk", "install 99", 30, "no disk 99 is attached", expects=0,
         note="a disk number that is not attached: the list answers with a sentence"),
    Case("rows-dmg-e-nodisk", "install -e 99", 30, "no disk 99 is attached", expects=1),
    Case("rows-dmg-bare", "install", 30,
         ("usb0-1", "this is the volume the computer started from"),
         note="no number at all: the bare form lists rather than fails"),
    Case("rows-dmg-nonum", "install -e", 30, "usage: install -e DISK", expects=2),
    Case("rows-dmg-notdisk", "install abc", 30, "abc is not a disk", expects=2),
    Case("rows-dmg-long",
         "install " + "a" * 512,
         30, "is not a disk", expects=2,
         note="a word of 512 a's: the shell and the answer carry it whole, and it ends in a "
              "sentence"),
    Case("rows-dmg-e-boot", "install -e 1", 30,
         ("this is the volume the computer started from"), expects=1,
         note="an erase of the disk Bramble started from: refused with a sentence"),
    Case("rows-dmg-e-boot-held",
         "touch /Packages/chold-fat2; cattach.app --serve /Packages/chold-fat2; install -e 1 -y banana",
         60, "this is the volume the computer started from", expects=1,
         note="an erase of the boot disk with a file held open on it and a confirmation that "
              "is wrong: the boot-volume refusal speaks first, and nothing is written"),
    Case("rows-dmg-r-wrong", "install -r 1 -y banana", 30,
         "this is the volume the computer started from", expects=1,
         note="an install onto the boot disk with a wrong confirmation: refused"),
    Case("rows-dmg-r-noconfirm", "install -r 1", 30,
         "an install erases the disk, so it needs -y as well as the confirmation", expects=1),
    Case("rows-dmg-eject-99", "ctl eject 99", 30,
         "The disk couldn't be ejected", expects=1),
    Case("rows-dmg-eject-bare", "ctl eject", 30, "That disk is not known.", expects=1),
    Case("rows-dmg-lsblk-x", "lsblk -x", 30, "invalid option", expects=1),
    Case("rows-dmg-ep-nodisk",
         "ctl install eraseplan 99 fat32 DATA",
         60, ("no disk 99 is attached",), expects=1,
         note="an erase plan for a disk that is not attached: a sentence, not a write"),
    Case("rows-dmg-ep-bare",
         "ctl install eraseplan",
         60, ("usage: install eraseplan DISK-ID FORMAT NAME",), expects=1,
         note="an erase plan with no disk at all: the usage sentence"),
    Case("rows-dmg-df-junk", "df --junkflag", 30, "unrecognized option", expects=1),
    Case("rows-dmg-after",
         "rm -f /Packages/chold-fat2 /Packages/chold-fat2.pid;"
         " md5sum /Packages/wyse-usr.list > /tmp/s3-dmg-after.md5;"
         " ls -l /Packages > /tmp/s3-dmg-after-ls;"
         " ls -l / > /tmp/s3-dmg-after-root;"
         " cmp /tmp/s3-dmg-before.md5 /tmp/s3-dmg-after.md5 &&"
         " cmp /tmp/s3-dmg-before-ls /tmp/s3-dmg-after-ls &&"
         " cmp /tmp/s3-dmg-before-root /tmp/s3-dmg-after-root &&"
         " echo nothing written",
         60, "nothing written",
         note="the stick's volumes as the guest reads them, before and after the damaged "
              "inputs: the package checksum, the FAT listing and the system-volume listing "
              "are the same, so none of them wrote"),
]

# Programs in user/linux/* that this gate does not run, and why. The gate has to say
# this out loud: a table of 30 rows with no mention of what is missing reads as
# coverage that was not measured.
SKIPPED = {
    "webkern": "several sources, a hand-written .S and a dynamic libc; it is built by the webkern rule, not as a static single file",
    "glibctest": "glibc and dlopen, built by the glibc rules; the musl static build this gate uses cannot express it",
    "czsh": "drives the zsh app, which is not in this image",
    "cdebug": "a kit of ten little programs for the debugger, run by test-dtb; dyn.c and scale.c are one program in two files",
    "nodetest": "no C source, it is the Node.js test",
    "rfiles": "no C source",
    "rhello": "no C source",
    "rpanic": "no C source",
}


class Lines(socketserver.StreamRequestHandler):
    """What csock.app expects of a TCP peer: uppercase an echo, bulk-fill a length."""

    def handle(self):
        line = self.rfile.readline().decode(errors="replace").rstrip("\n")
        if line.startswith("echo "):
            self.wfile.write(line[5:].upper().encode() + b"\n")
        elif line.startswith("bulk "):
            n = int(line[5:])
            self.wfile.write(bytes(ord("a") + i % 26 for i in range(n)))


class Pong(socketserver.BaseRequestHandler):
    def handle(self):
        data, sock = self.request
        # csock.app sends `ping` and wants `pong`; fwtest sends `ping\n` and wants any
        # reply at all. Answer both with the same bytes, so neither sees a different
        # peer from the one the other was written against.
        if data in (b"ping", b"ping\n"):
            sock.sendto(b"pong", self.client_address)


def serve_sockets():
    """The host side of csock.app, on 127.0.0.1, which QEMU's user mode networking
    reaches as 10.0.2.2."""
    tcp = socketserver.ThreadingTCPServer(("127.0.0.1", 0), Lines)
    udp = socketserver.ThreadingUDPServer(("127.0.0.1", 0), Pong)
    for s in (tcp, udp):
        s.daemon_threads = True
        threading.Thread(target=s.serve_forever, daemon=True).start()
    return tcp.server_address[1], udp.server_address[1]


class Guest:
    """One booted Wyse machine, driven over the serial line."""

    def __init__(self, stick, smp, keep_log, tcp, udp, monitor):
        self.stick = stick
        self.smp = smp
        self.keep_log = keep_log
        self.tcp, self.udp = tcp, udp
        self.monitor = monitor
        self.out = bytearray()
        self.lock = threading.Lock()
        self.proc = None
        self.log = None
        self.vars = None

    def boot(self, net):
        # A new machine starts with an empty stream. Left over from the boot before,
        # the old prompt would answer `login` before the firmware had even run, and
        # the gate would type into a machine that is not up and call it a shell.
        with self.lock:
            self.out = bytearray()
        self.vars = tempfile.mktemp(suffix=".fd", prefix="stage3-vars-")
        shutil.copyfile(VARS_FD, self.vars)
        cmd = [
            QEMU, "-machine", "q35", "-cpu", "max", "-m", "2G", "-smp", str(self.smp),
            "-display", "none", "-serial", "stdio", "-no-reboot",
            "-monitor", f"unix:{self.monitor},server,nowait",
            "-drive", f"if=pflash,format=raw,readonly=on,file={CODE_FD}",
            "-drive", f"if=pflash,format=raw,file={self.vars}",
            "-device", "qemu-xhci",
            "-drive", f"if=none,id=stick,format=raw,snapshot=on,file={self.stick}",
            "-device", "usb-storage,drive=stick,bootindex=0",
        ]
        # The NIC is off unless a case needs it: with it on, the kernel does DHCP,
        # asks a time server, takes an IPv6 address and prints a `net: eth0` report
        # every ten seconds on the serial line this gate reads its answers from.
        if net:
            cmd += ["-netdev", f"user,id=n0,dhcpstart={DHCP_LEASE}",
                    "-device", f"virtio-net-pci,netdev=n0,mac={NIC_MAC}"]
        if self.keep_log:
            # The log is opened afresh on every boot, so the truncation happens once, when the
            # gate is made: a run that added itself to the previous run's file made its own lines
            # impossible to trust.
            if not getattr(self, "opened", False):
                open(self.keep_log, "w").close()
                self.opened = True
            self.log = open(self.keep_log, "a")
        self.proc = subprocess.Popen(
            cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT, start_new_session=True,
        )
        threading.Thread(target=self._pump, daemon=True).start()

    def _pump(self):
        # read1, not read: BufferedReader.read(4096) blocks until 4096 bytes
        # have arrived, so a prompt or a command's answer sat unseen behind a
        # quiet serial line and the gate timed out on a machine that had
        # already answered.
        for chunk in iter(lambda: self.proc.stdout.read1(4096), b""):
            with self.lock:
                self.out += chunk
            if self.log:
                self.log.write(chunk.decode(errors="replace"))
                self.log.flush()

    def text(self):
        with self.lock:
            return ANSI.sub("", bytes(self.out).decode(errors="replace"))

    def wait(self, pattern, seconds, start=0, abort=None):
        end = time.monotonic() + seconds
        want = re.compile(pattern)
        give_up = re.compile(abort) if abort else None
        while time.monotonic() < end:
            text = self.text()[start:]
            m = want.search(text)
            if m:
                return m, start + m.start(), time.monotonic()
            if give_up and give_up.search(text):
                # The answer is never coming: the kernel said it halted a core, or
                # the machine went through the firmware. Burning the rest of the
                # budget on a dead session measures nothing and hides the row that
                # follows it, so stop now and let the caller report and reboot.
                return None, 0, time.monotonic()
            if self.proc.poll() is not None:
                return None, 0, time.monotonic()
            time.sleep(0.05)
        return None, 0, time.monotonic()

    def send(self, line):
        if self.proc.poll() is not None:
            return False
        try:
            self.proc.stdin.write((line + "\r\n").encode())
            self.proc.stdin.flush()
        except (BrokenPipeError, OSError, ValueError):
            return False
        return True

    def login(self, seconds=BOOT_TIMEOUT):
        """Answer the login prompt however the boot arranges it.

        The prompt is not newline-terminated and the boot log keeps writing over
        it - the mount lines and the deferred USB report land on the same line -
        so this is a loop over the stream rather than a wait for one string, and
        it re-answers a prompt that comes back. A machine still laying out a
        239 MB store when the username is typed takes longer to ask for the
        password than the whole boot, so the budget is the caller's."""
        end = time.monotonic() + seconds
        sent_user = sent_pass = 0
        text = ""
        while time.monotonic() < end:
            text = self.text()
            if re.search(r"root@bramble:[^\n]*[#$]", text):
                return True
            asks = len(re.findall(r"Password: ", text))
            prompts = len(re.findall(r"bramble login: ", text))
            if asks > sent_pass:
                self.send("root")
                sent_pass += 1
            elif prompts > sent_user and asks == sent_pass:
                self.send("root")
                sent_user += 1
            if self.proc.poll() is not None:
                break
            time.sleep(0.25)
        for line in [l for l in text.splitlines() if l.strip()][-4:]:
            print(f"          last lines: {line[:120]}", flush=True)
        return False

    def expect(self, marker, seconds, start=0):
        """Wait for one uniquely tagged answer, so an answer that comes back late
        can never be read as the next program's. A kernel fatal line or a firmware
        reset in the same window ends the wait early: that program is not coming."""
        return self.wait(rf"{marker}=(\d+)", seconds, start, abort=DEAD)

    def sync(self, seconds=90):
        """Prove the shell is answering before anything is measured: the boot log is
        still writing over the prompt at login, and keystrokes typed into that settle
        whenever they like."""
        rc, _, _ = self.run("true", seconds, tag="sync")
        return rc is not None

    def run(self, command, seconds, tag=None):
        """Run one command and return (exit code or None, output, wall seconds)."""
        start = len(self.text())
        marker = f"{RC}{getattr(self, '_n', 0)}"
        self._n = getattr(self, "_n", 0) + 1
        if not self.send(f"{command}; echo {marker}=$?"):
            return None, "", 0.0
        began = time.monotonic()
        m, at, _ = self.expect(marker, seconds, start)
        secs = time.monotonic() - began
        if not m:
            return None, self.text()[start:], secs
        rc = int(m.group(1))
        # `expect` hands back the match and the absolute offset it found it at.
        # The match's own start is relative to the slice it searched, so cutting
        # the text with m.start() against an absolute `start` threw away the
        # program's whole answer - which is how a control row that printed its
        # line on the serial read as "exit 0 but never printed".
        body = self.text()[start:at]
        # Drop the line the tty gave back, which is the command this call typed.
        # It ends with the CR that the Enter key produced, not a newline, so
        # cutting at the first newline can take the answer away with the echo -
        # which is how a builtin that printed its line and exited 0 came to read
        # as "never printed". The command's own tail is the cut that cannot be
        # mistaken for output, because output does not repeat what was typed.
        tail = body.split(marker + "=$?", 1)
        if len(tail) == 2:
            body = tail[1].lstrip("\r\n")
        elif "\n" in body:
            body = body.split("\n", 1)[1]
        return rc, body, secs

    def interrupt(self):
        try:
            self.proc.stdin.write(b"\x03")
            self.proc.stdin.flush()
        except (BrokenPipeError, OSError, ValueError):
            pass

    def alive(self):
        return self.proc.poll() is None

    def close(self):
        if self.log:
            self.log.close()
            self.log = None
        if self.proc and self.alive():
            try:
                import socket as s
                c = s.socket(s.AF_UNIX, s.SOCK_STREAM)
                c.settimeout(2)
                c.connect(self.monitor)
                c.sendall(b"quit\n")
                c.close()
            except OSError:
                pass
            try:
                self.proc.wait(timeout=8)
            except subprocess.TimeoutExpired:
                os.killpg(os.getpgid(self.proc.pid), signal.SIGTERM)
                try:
                    self.proc.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    os.killpg(os.getpgid(self.proc.pid), signal.SIGKILL)
        for f in (self.vars,):
            if f and os.path.exists(f):
                os.unlink(f)


def clip(line, n):
    """Shorten a line for the row without cutting a number in half: where the tail
    holds a number, keep the tail and give up the front instead."""
    line = re.sub(r"\s+", " ", line.strip())
    if len(line) <= n:
        return line
    m = re.search(r"(0x[0-9a-f]+|\d+)\D*$", line)
    if m and len(line) - m.start() < n // 2:
        keep = line[m.start():]
        return line[:n - len(keep) - 4].rstrip() + "... " + keep
    return line[:n - 3] + "..."


def first_error(output):
    """The program's own first complaint. A `crashed:` line is not an error message
    from the program - it is the kernel's report, and it has its own channel, which
    keeps the pc whole. Reporting it here as well is what cut eleven pcs in run 4.
    A line carrying FAILED is a check's own verdict and comes first: a pass line
    that only holds the word error ("answered every round, with no error") used to
    be reported as the reason for another check's failure. Without a FAILED line,
    this answers exactly what it did before."""
    lines = [l.strip() for l in output.splitlines()]
    for line in lines:
        if line and "FAILED" in line and not CRASH.search(line):
            return clip(line, 140)
    for line in lines:
        if line and ERRORISH.search(line) and not CRASH.search(line):
            return clip(line, 140)
    for line in lines:
        if line and not CRASH.search(line):
            return clip(line, 140)
    return ""


def first_syscall(window):
    m = SYSCALL.search(window)
    return clip(m.group(0), 140) if m else ""


def first_kernel_fault(window):
    """The kernel's own fatal line, if this program's window contains one."""
    m = KERNEL_FAULT.search(window)
    return clip(m.group(0), 140) if m else ""


def first_crash(window, name, elf_dir="build/linux", image_at=IMAGE_AT):
    """The kernel's own line about the program dying: the words it used, the pc whole,
    and that pc resolved in the program's ELF. The first line wins, which is what
    `first fault line` has always meant here; `name` only picks a better line when the
    kernel named a task other than the row (the child of a fork, say)."""
    if not window:
        return ""
    hit = None
    for m in CRASH.finditer(window):
        hit = m
        if m.group("prog").replace(".app", "") == name.replace(".app", ""):
            break
    if hit is None:
        return ""
    what = re.sub(r"\s+", " ", hit.group("what")).strip()
    v = CRASH_VECTOR.search(what)
    if v:
        vector = int(v.group(1), 16)
        what = f"{what}: {VECTORS.get(vector, f'vector {vector:#x}')}"
    pc = int(hit.group("pc"), 16)
    said = f"{hit.group('prog')}: {what}"
    return f"{said} at {describe_pc(hit.group('prog'), pc, elf_dir, image_at)}"


def replay_log(path, elf_dir, image_at):
    """Print the crash rows of a captured serial log, the way the gate would have
    printed them live. One row per answer the shell gave, so a log can be re-read
    after the harness changes without booting the machine again."""
    try:
        with open(path, "rb") as fh:
            text = ANSI.sub("", fh.read().decode(errors="replace"))
    except OSError as e:
        print(f"stage 3 replay: {path}: {e}", flush=True)
        return 2
    answers = list(re.finditer(rf"{RC}(\d+)=(\d+)", text))
    if not answers:
        print(f"stage 3 replay: {path} holds no {RC} answers; it is not a gate log", flush=True)
        return 2
    print(f"stage 3 replay of {path}: {len(answers)} answered commands, no verdicts here", flush=True)
    print(f"{'PROGRAM':11} {'RC':>4}  EVIDENCE", flush=True)
    resolved = bare = 0
    prev = 0
    for m in answers:
        window = text[prev:m.start()]
        prev = m.end()
        typed = re.findall(r"[#$] ([^\r\n]*?); echo " + RC, window)
        command = typed[-1] if typed else "(no command line)"
        first = command.strip().split(" ")[0]
        app = re.search(r"([\w.-]+)\.app\b", command)
        if app:
            prog = app.group(1)
        elif "stage3-control" in command:
            prog = "shell"
        else:
            prog = next((c.name for c in CASES if re.search(rf"\b{c.name}\b", command)),
                        (first[:-4] if first.endswith(".app") else first) or "?")
        rc = int(m.group(2))
        crash = first_crash(window, prog, elf_dir, image_at)
        if crash:
            resolved += 1
        elif rc:
            bare += 1
        print(f"{prog:11} {rc:>4}  {crash or f'no crash line in the window; the command was `{command[:60]}`'}",
              flush=True)
    print(f"\nreplay: {resolved} rows carried a crash line, {bare} failed without one, "
          f"of {len(answers)} answered", flush=True)
    return 0


def main():
    args = sys.argv[1:]
    def flag(name, default=None, cast=str):
        if name in args:
            return cast(args[args.index(name) + 1])
        return default

    smp = int(flag("--smp", "4", int))
    keep_log = flag("--keep-log", os.path.join(ROOT, "build/wyse/stage3.log"))
    only = (flag("--only") or "").split(",") if flag("--only") else []
    boot_timeout = int(flag("--boot-timeout", str(BOOT_TIMEOUT), int))
    elf_dir = flag("--elf-dir", os.path.join(ROOT, "build/linux"))
    image_at_raw = flag("--image-at")
    image_at = int(image_at_raw, 0) if image_at_raw else IMAGE_AT
    # The programs the stick was made with. One without a case here would be
    # packed, never run, and never missed.
    packed = set((flag("--packed") or "").split())
    if "strace" not in packed:
        # The debuggers come from the port builds, which are not part of this
        # repository's own tree: see STAGE3_SAVED_APPS. Without them the rows are
        # dropped here and the packed list above is unchanged, so nothing is missed.
        CASES[:] = [c for c in CASES if c.name not in ("strace", "gdb")]
    untested = packed - {c.name for c in CASES}
    if untested:
        sys.exit("wyse-stage3-test: packed but never run: " + ", ".join(sorted(untested)))
    replay = flag("--from-log")
    if replay:
        # Parsing only: re-read a serial log that a previous run captured and print
        # the same crash resolutions a live row would have carried. It boots nothing,
        # so it can never be the gate; it is how the gate's own eyes get checked.
        sys.exit(replay_log(replay, elf_dir, image_at))
    work = tempfile.mkdtemp(prefix="stage3-")
    monitor = os.path.join(work, "monitor")

    # A name runs every row of that program; a whole command (`cpi.app exec`) or
    # just its last word (`exec`) runs the rows it names.
    cases = [c for c in CASES if not only or c.name in only or c.command in only
             or c.command.split()[-1] in only]

    stick = flag("--stick", os.path.join(ROOT, "build/wyse/stage3-stick.img"))
    if not os.path.exists(stick):
        sys.exit(f"stage 3 gate: no stick at {stick}; `make test-stage3` builds it")
    # A stick older than the packed programs is a stick that does not hold them,
    # and every row of it would be a 127 saying so. Say it once, here, in words.
    packed = "build/stage3-apps"
    if os.path.isdir(packed):
        newest = max((os.path.getmtime(os.path.join(packed, f)) for f in os.listdir(packed) if f.endswith(".app")), default=0.0)
        if newest > os.path.getmtime(stick):
            print(f"  WARNING: {stick} is older than {packed}/*.app; the programs are"
                  " not in it, run `make test-stage3` first", flush=True)

    if os.path.exists(monitor):
        os.unlink(monitor)
    # One run, one log: the file is truncated here and appended to by every boot of
    # this run, including the ones the machine takes back on after a reset.
    if keep_log:
        open(keep_log, "w").close()
    tcp, udp = serve_sockets()

    print(f"stage 3 gate: {len(cases)} programs, {smp} cores, stick {stick}", flush=True)
    print(f"{'RESULT':7} {'PROGRAM':11} {'RC':>4} {'SECONDS':>7}  EVIDENCE", flush=True)
    results = []
    net = flag("--net", "auto") == "on" or any(c.needs_net for c in cases)
    guest = Guest(stick, smp, keep_log, tcp, udp, monitor)

    def start_boot():
        """Boot and log in, once and then once more: the host this gate runs on is
        shared, and a boot that loses the CPU for a minute is not a kernel fault."""
        for attempt in (1, 2):
            began = time.monotonic()
            guest.boot(net)
            if guest.login(boot_timeout) and guest.sync():
                # The boot-to-shell time the stage measures: firmware, kernel, the
                # deferred USB report, the login, and the first answered command.
                print(f"        shell reachable in {time.monotonic() - began:.1f} s"
                      f" (boot {attempt})", flush=True)
                return True
            print(f"          boot {attempt} did not reach a shell; trying again", flush=True)
            guest.close()
        return False

    if not start_boot():
        print("FAIL  (boot)      no shell prompt; nothing else can be measured", flush=True)
        guest.close()
        sys.exit(1)

    for case in cases:
        command = case.command.replace("{tcp}", str(tcp)).replace("{udp}", str(udp))
        before = len(guest.text())
        rc, body, secs = guest.run(command, case.seconds)
        window = "\n".join(
            line for line in guest.text()[before:].splitlines() if not NOISE.match(line)
        )
        if rc is None and RESET.search(window):
            # The machine is gone, which is not the same answer as a slow program:
            # an x86 program that faults the kernel's own exception path can take
            # everything down with it, and the honest line says so.
            results.append(("DOWN", case.name, None, round(secs, 1), "the machine reset"))
            print(f"DOWN    {case.name:11} {'-':>4} {secs:>7.1f}  the machine reset while it ran", flush=True)
            if not start_boot():
                print("FAIL  (boot)      no shell prompt after the reset", flush=True)
                break
            continue
        if rc is None:
            # The kernel's fatal line belongs in the row: a program that never came
            # back usually left one behind it, and that is the whole evidence.
            fault = first_kernel_fault(window)
            # The wall seconds, not the budget: a row that stopped in 3 s because
            # the kernel said it halted a core is a different fact from one that
            # spent its whole budget, and the table has to tell them apart.
            why = f"no exit after {secs:.1f} s of {case.seconds} s"
            results.append(("HANG", case.name, None, round(secs, 1), fault))
            print(f"HANG    {case.name:11} {'-':>4} {secs:>7.1f}  {why}"
                  + (f" | kernel: {fault}" if fault else ""), flush=True)
            mark = len(guest.text())
            guest.interrupt()
            # Ask whether the console came back from where the command left it. An
            # unbounded search finds the prompt the boot printed minutes ago and
            # calls a wedged session healthy - which is how one dead program turned
            # every later row into a timeout instead of a reboot.
            m, _, _ = guest.wait(PROMPT.pattern, 15, mark)
            if not m or not guest.alive():
                print("        console did not come back; booting the machine again", flush=True)
                guest.close()
                if not start_boot():
                    print("FAIL  (boot)      no shell prompt after the restart", flush=True)
                    break
            continue
        evidence = first_error(body) if rc != case.expects else ""
        if rc == 127:
            # 127 is the shell saying there is no such command in this image. That
            # is the gate's own packing, not an answer from the program, and it is
            # not honest to count it as a failing test.
            results.append(("MISSING", case.name, rc, round(secs, 1), "not in the image"))
            print(f"{'MISSING':7} {case.name:11} {rc:>4} {secs:>7.1f}"
                  "  the shell could not find it: not packed into this stick", flush=True)
            continue
        verdict_ok = case.verdict_ok(body)
        status = "PASS" if rc == case.expects and verdict_ok else "FAIL"
        if rc != case.expects and not evidence:
            evidence = (f"exit {rc}, expected {case.expects}; "
                        f"last line {body.strip().splitlines()[-1][:60] if body.strip() else '(nothing)'}")
        if rc == case.expects and not verdict_ok:
            want = ", ".join(repr(v) for v in case.verdict_lines())
            evidence = (f"exit {rc} but never printed {want}; last line "
                        f"{body.strip().splitlines()[-1][:60] if body.strip() else '(nothing)'}")
        if status == "FAIL":
            call = first_syscall(window)
            crash = first_crash(window, case.name, elf_dir, image_at)
            fault = first_kernel_fault(window)
            said = "; ".join(x for x in (crash, call, fault) if x)
            if said:
                evidence = f"{evidence} | kernel: {said}" if evidence else f"kernel: {said}"
        if case.note:
            # A row that is weaker than it reads, or that leaves something running, says
            # so in the table rather than in a comment in this file.
            evidence = f"{evidence} | note: {case.note}" if evidence else f"note: {case.note}"
        tag = "PASS*" if case.name == "shell" and status == "PASS" else status
        results.append((status, case.name, rc, round(secs, 1), evidence))
        print(f"{tag:7} {case.name:11} {rc:>4} {secs:>7.1f}  {evidence}", flush=True)

    guest.close()
    passed = sum(1 for r in results if r[0] == "PASS")
    failed = sum(1 for r in results if r[0] == "FAIL")
    hung = sum(1 for r in results if r[0] == "HANG")
    down = sum(1 for r in results if r[0] == "DOWN")
    missing = sum(1 for r in results if r[0] == "MISSING")
    print("\n  PASS* is the control row: the shell itself, no x86 program involved.", flush=True)
    print(f"\nsummary: {passed} PASS, {failed} FAIL, {hung} HANG, {down} DOWN,"
          f" {missing} MISSING of {len(results)} run", flush=True)
    if missing:
        print("  MISSING is rc 127: the program is not in the stick the gate booted."
              " It is not a verdict on the program.", flush=True)
    for name, why in sorted(SKIPPED.items()):
        print(f"  not run: {name:11} {why}", flush=True)
    shutil.rmtree(work, ignore_errors=True)
    sys.exit(0 if failed == hung == down == missing == 0 else 1)


if __name__ == "__main__":
    main()
