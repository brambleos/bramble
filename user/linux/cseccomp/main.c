#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/audit.h>
#include <linux/filter.h>
#include <linux/seccomp.h>
#include <pthread.h>
#include <signal.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/prctl.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <time.h>
#include <ucontext.h>
#include <unistd.h>

#if defined(__aarch64__)
#define AUDIT_ARCH_SELF AUDIT_ARCH_AARCH64
#else
#define AUDIT_ARCH_SELF AUDIT_ARCH_X86_64
#endif

#define SELF "/Applications/cseccomp.app"
#define NR offsetof(struct seccomp_data, nr)
#define ARCH offsetof(struct seccomp_data, arch)
#define IP offsetof(struct seccomp_data, instruction_pointer)
#define ARG(n) offsetof(struct seccomp_data, args[n])
#define LEN(f) (sizeof(f) / sizeof((f)[0]))
#define LDW(k) BPF_STMT(BPF_LD | BPF_W | BPF_ABS, k)
#define RET(k) BPF_STMT(BPF_RET | BPF_K, k)

/* cs_getgid and cs_skip place the syscall number themselves, so that a filter can be seen
   refusing the call and the instruction after it can be found by label. The number comes
   from <sys/syscall.h> and is stringified into the text, which keeps the arm64 build on 176
   and 173 and gives this build SYS_getgid and SYS_getppid: on x86-64 those are 104 and 110,
   and the 176 and 173 this file used to carry in its x86 text are the arm64 numbers, so the
   x86 build was asking for two other calls. */
#define CS_STR2(x) #x
#define CS_STR(x) CS_STR2(x)

#if defined(__aarch64__)
__asm__(
    ".text\n"
    ".global cs_getgid\n"
    ".type cs_getgid, %function\n"
    "cs_getgid:\n"
    "  mov x8, #" CS_STR(SYS_getgid) "\n"
    "  svc #0\n"
    ".global cs_getgid_after\n"
    "cs_getgid_after:\n"
    "  ret\n"
    ".global cs_skip\n"
    ".type cs_skip, %function\n"
    "cs_skip:\n"
    "  mov x8, #" CS_STR(SYS_getppid) "\n"
    "  svc #0\n"
    ".global cs_skip_after\n"
    "cs_skip_after:\n"
    "  mov x0, #1\n"
    "  ret\n");
#else
// The x86_64 form: the same two calls, number in eax, the SYSCALL instruction.
__asm__(
    ".text\n"
    ".global cs_getgid\n"
    ".type cs_getgid, %function\n"
    "cs_getgid:\n"
    "  mov $" CS_STR(SYS_getgid) ", %eax\n"
    "  syscall\n"
    ".global cs_getgid_after\n"
    "cs_getgid_after:\n"
    "  ret\n"
    ".global cs_skip\n"
    ".type cs_skip, %function\n"
    "cs_skip:\n"
    "  mov $" CS_STR(SYS_getppid) ", %eax\n"
    "  syscall\n"
    ".global cs_skip_after\n"
    "cs_skip_after:\n"
    "  mov $0x1, %eax\n"
    "  ret\n");
#endif

extern long cs_getgid(void);
extern char cs_getgid_after[];
extern long cs_skip(void);
extern char cs_skip_after[];

static int checks, failures;

static void check(int ok, const char *what) {
    checks++;
    if (ok) {
        printf("cseccomp: %s: ok\n", what);
    } else {
        failures++;
        printf("BAD %s (errno %d)\n", what, errno);
    }
    fflush(stdout);
}

static void need(int ok, int step) {
    if (!ok) {
        printf("cseccomp: child step %d failed (errno %d)\n", step, errno);
        fflush(stdout);
        _exit(step);
    }
}

static long sc(long op, long flags, const void *args) {
    return syscall(SYS_seccomp, op, flags, args);
}

static long load(struct sock_filter *f, unsigned short n, long flags) {
    struct sock_fprog p = {n, f};
    return sc(SECCOMP_SET_MODE_FILTER, flags, &p);
}

static long on(long nr, unsigned ret, long flags) {
    struct sock_filter f[] = {
        LDW(NR),
        BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, (unsigned)nr, 0, 1),
        RET(ret),
        RET(SECCOMP_RET_ALLOW),
    };
    return load(f, LEN(f), flags);
}

static int fails_with(long r, int e) {
    return r == -1 && errno == e;
}

static int killed_by(int st, int sig) {
    return WIFSIGNALED(st) && WTERMSIG(st) == sig;
}

static int exited_with(int st, int code) {
    return WIFEXITED(st) && WEXITSTATUS(st) == code;
}

static int gone(volatile pid_t *tid) {
    for (int k = 0; k < 10000; k++) {
        if (*tid != 0 && syscall(SYS_tgkill, getpid(), *tid, 0) == -1 && errno == ESRCH) return 1;
        usleep(1000);
    }
    return 0;
}

static int status_says(const char *line) {
    char buf[4096];
    int fd = open("/proc/self/status", O_RDONLY);
    if (fd < 0) return 0;
    ssize_t n = read(fd, buf, sizeof buf - 1);
    close(fd);
    if (n <= 0) return 0;
    buf[n] = 0;
    return strstr(buf, line) != NULL;
}

static int other_status_says(pid_t pid, const char *line) {
    char path[64], buf[4096];
    snprintf(path, sizeof path, "/proc/%d/status", pid);
    int fd = open(path, O_RDONLY);
    if (fd < 0) return 0;
    ssize_t n = read(fd, buf, sizeof buf - 1);
    close(fd);
    if (n <= 0) return 0;
    buf[n] = 0;
    return strstr(buf, line) != NULL;
}

static int child(void (*fn)(void)) {
    fflush(stdout);
    pid_t pid = fork();
    if (pid == 0) {
        fn();
        fflush(stdout);
        _exit(0);
    }
    int st = -1;
    waitpid(pid, &st, 0);
    if (!WIFEXITED(st) || WEXITSTATUS(st) != 0) printf("cseccomp: child status %#x\n", st);
    return st;
}

static volatile int sys_sig, sys_code, sys_errno, sys_nr, traps, move_pc;
static volatile unsigned sys_arch;
static void *volatile sys_addr;
static volatile unsigned long sys_regs[16], sys_pc; // sys_regs[14] is RCX (x86 only)
static volatile long fake = 4242;

static void on_sigsys(int sig, siginfo_t *si, void *ctx) {
    ucontext_t *uc = ctx;
    sys_sig = sig;
    sys_code = si->si_code;
    sys_errno = si->si_errno;
    sys_addr = si->si_call_addr;
    sys_nr = si->si_syscall;
    sys_arch = si->si_arch;
#if defined(__aarch64__)
    for (int k = 0; k < 9; k++) sys_regs[k] = uc->uc_mcontext.regs[k];
    sys_pc = uc->uc_mcontext.pc;
    traps++;
    uc->uc_mcontext.regs[0] = fake;
    if (move_pc) uc->uc_mcontext.pc += 4;
#else
    for (int k = 0; k < 15; k++) sys_regs[k] = uc->uc_mcontext.gregs[k];
    sys_pc = uc->uc_mcontext.gregs[REG_RIP];
    traps++;
    uc->uc_mcontext.gregs[REG_RAX] = fake;
    // The saved RIP is already past the two-byte SYSCALL instruction, so
    // one more instruction must be skipped to land on the ret: the
    // `mov $0x1, %eax` after it is five bytes.
    if (move_pc) uc->uc_mcontext.gregs[REG_RIP] += 5;
#endif
}

static void catch_sigsys(void) {
    struct sigaction sa;
    memset(&sa, 0, sizeof sa);
    sa.sa_sigaction = on_sigsys;
    sa.sa_flags = SA_SIGINFO;
    sigaction(SIGSYS, &sa, NULL);
}

static void t_before(void) {
    check(prctl(PR_GET_SECCOMP, 0, 0, 0, 0) == 0 && prctl(PR_GET_NO_NEW_PRIVS, 0, 0, 0, 0) == 0, "no filter and no no_new_privs at start");
    check(status_says("Seccomp:\t0\n") && status_says("Seccomp_filters:\t0\n") && status_says("NoNewPrivs:\t0\n"), "/proc/self/status shows Seccomp 0, Seccomp_filters 0, NoNewPrivs 0");
}

static void t_probes(void) {
    check(fails_with(prctl(PR_SET_SECCOMP, SECCOMP_MODE_FILTER, NULL, 0, 0), EFAULT), "prctl(PR_SET_SECCOMP, FILTER, NULL) answers EFAULT");
    check(fails_with(sc(SECCOMP_SET_MODE_FILTER, SECCOMP_FILTER_FLAG_TSYNC, NULL), EFAULT), "seccomp(FILTER, TSYNC, NULL) answers EFAULT");
    check(prctl(PR_GET_SECCOMP, 0, 0, 0, 0) == 0, "the probes changed nothing");
    unsigned have[] = {SECCOMP_RET_KILL_PROCESS, SECCOMP_RET_KILL_THREAD, SECCOMP_RET_TRAP, SECCOMP_RET_ERRNO, SECCOMP_RET_TRACE, SECCOMP_RET_LOG, SECCOMP_RET_ALLOW};
    int all = 1;
    for (unsigned k = 0; k < LEN(have); k++) all &= sc(SECCOMP_GET_ACTION_AVAIL, 0, &have[k]) == 0;
    check(all, "GET_ACTION_AVAIL: kill_process, kill_thread, trap, errno, trace, log and allow");
    unsigned notif = SECCOMP_RET_USER_NOTIF, junk = 0x12340000;
    check(fails_with(sc(SECCOMP_GET_ACTION_AVAIL, 0, &notif), EOPNOTSUPP) && fails_with(sc(SECCOMP_GET_ACTION_AVAIL, 0, &junk), EOPNOTSUPP), "GET_ACTION_AVAIL: user_notif and an unknown action answer EOPNOTSUPP");
    check(fails_with(sc(SECCOMP_GET_ACTION_AVAIL, 1, &have[0]), EINVAL) && fails_with(sc(SECCOMP_GET_ACTION_AVAIL, 0, NULL), EFAULT), "GET_ACTION_AVAIL: flags EINVAL, bad pointer EFAULT");
    struct seccomp_notif_sizes sizes = {0, 0, 0};
    check(sc(SECCOMP_GET_NOTIF_SIZES, 0, &sizes) == 0 && sizes.seccomp_notif == 80 && sizes.seccomp_notif_resp == 24 && sizes.seccomp_data == 64, "GET_NOTIF_SIZES: 80, 24, 64");
    struct sock_filter allow[] = {RET(SECCOMP_RET_ALLOW)};
    check(fails_with(load(allow, 1, SECCOMP_FILTER_FLAG_NEW_LISTENER), EINVAL), "NEW_LISTENER answers EINVAL");
    check(fails_with(load(allow, 1, 1 << 10), EINVAL) && fails_with(sc(99, 0, NULL), EINVAL) && fails_with(sc(SECCOMP_SET_MODE_STRICT, 1, NULL), EINVAL), "unknown flags, unknown operation and strict mode with flags answer EINVAL");
    check(fails_with(prctl(PR_SET_SECCOMP, 3, 0, 0, 0), EINVAL) && fails_with(prctl(PR_SET_NO_NEW_PRIVS, 0, 0, 0, 0), EINVAL) && fails_with(prctl(PR_GET_NO_NEW_PRIVS, 1, 0, 0, 0), EINVAL), "prctl: bad mode and bad no_new_privs arguments answer EINVAL");
    check(prctl(PR_GET_SECCOMP, 0, 0, 0, 0) == 0, "nothing was installed");
}

static void t_validator(void) {
    struct {
        const char *why;
        struct sock_filter f[4];
        int n;
    } bad[] = {
        {"no RET at the end", {LDW(NR)}, 1},
        {"unaligned load", {LDW(1), RET(SECCOMP_RET_ALLOW)}, 2},
        {"load past seccomp_data", {LDW(64), RET(SECCOMP_RET_ALLOW)}, 2},
        {"16-bit load", {BPF_STMT(BPF_LD | BPF_H | BPF_ABS, 0), RET(SECCOMP_RET_ALLOW)}, 2},
        {"8-bit load", {BPF_STMT(BPF_LD | BPF_B | BPF_ABS, 0), RET(SECCOMP_RET_ALLOW)}, 2},
        {"indirect load", {BPF_STMT(BPF_LD | BPF_W | BPF_IND, 0), RET(SECCOMP_RET_ALLOW)}, 2},
        {"MSH load", {BPF_STMT(BPF_LDX | BPF_B | BPF_MSH, 0), RET(SECCOMP_RET_ALLOW)}, 2},
        {"jump past the end", {LDW(NR), BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, 1, 0, 1), RET(SECCOMP_RET_ALLOW)}, 3},
        {"JA past the end", {BPF_STMT(BPF_JMP | BPF_JA, 1), RET(SECCOMP_RET_ALLOW)}, 2},
        {"huge JA", {BPF_STMT(BPF_JMP | BPF_JA, 0xffffffff), RET(SECCOMP_RET_ALLOW)}, 2},
        {"divide by constant zero", {BPF_STMT(BPF_ALU | BPF_DIV | BPF_K, 0), RET(SECCOMP_RET_ALLOW)}, 2},
        {"modulo by constant zero", {BPF_STMT(BPF_ALU | BPF_MOD | BPF_K, 0), RET(SECCOMP_RET_ALLOW)}, 2},
        {"shift by 32", {BPF_STMT(BPF_ALU | BPF_LSH | BPF_K, 32), RET(SECCOMP_RET_ALLOW)}, 2},
        {"scratch word 16", {BPF_STMT(BPF_ST, 16), RET(SECCOMP_RET_ALLOW)}, 2},
        {"load of an unwritten scratch word", {BPF_STMT(BPF_LD | BPF_MEM, 3), RET(SECCOMP_RET_ALLOW)}, 2},
        {"scratch word written on one path only", {LDW(NR), BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, 1, 0, 1), BPF_STMT(BPF_ST, 2), BPF_STMT(BPF_LDX | BPF_MEM, 2)}, 4},
        {"unknown opcode", {BPF_STMT(0xe7, 0), RET(SECCOMP_RET_ALLOW)}, 2},
        {"RET X", {BPF_STMT(BPF_RET | BPF_X, 0), RET(SECCOMP_RET_ALLOW)}, 2},
    };
    int ok = 1;
    for (unsigned k = 0; k < LEN(bad); k++) {
        struct sock_filter f[5];
        memcpy(f, bad[k].f, sizeof bad[k].f);
        int n = bad[k].n;
        if (k == 15) f[n++] = (struct sock_filter)RET(SECCOMP_RET_ALLOW);
        if (!fails_with(load(f, n, 0), EINVAL)) {
            printf("cseccomp: validator took: %s\n", bad[k].why);
            ok = 0;
        }
    }
    static struct sock_filter big[4097];
    for (int k = 0; k < 4097; k++) big[k] = (struct sock_filter)LDW(NR);
    big[4096] = (struct sock_filter)RET(SECCOMP_RET_ALLOW);
    ok &= fails_with(load(big, 0, 0), EINVAL);
    ok &= fails_with(load(big, 4097, 0), EINVAL);
    ok &= prctl(PR_GET_SECCOMP, 0, 0, 0, 0) == 0;
    check(ok, "the validator refuses 20 bad programs with EINVAL (no RET, unaligned, out of range, 16 and 8-bit loads, IND, MSH, jumps past the end, constant divide by 0, shift 32, scratch 16, unwritten scratch, unknown opcodes, empty, 4097 long)");
}

static void c_big(void) {
    static struct sock_filter big[4096];
    for (int k = 0; k < 4095; k++) big[k] = (struct sock_filter)LDW(NR);
    big[4095] = (struct sock_filter)RET(SECCOMP_RET_ALLOW);
    for (int k = 0; k < 7; k++) need(load(big, 4096, 0) == 0, 1 + k);
    need(fails_with(load(big, 4096, 0), ENOMEM), 10);
    struct sock_filter mem[] = {
        LDW(NR),
        BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, 1, 0, 2),
        BPF_STMT(BPF_ST, 5),
        BPF_STMT(BPF_JMP | BPF_JA, 1),
        BPF_STMT(BPF_ST, 5),
        BPF_STMT(BPF_LDX | BPF_MEM, 5),
        RET(SECCOMP_RET_ALLOW),
    };
    need(load(mem, LEN(mem), 0) == 0, 11);
    need(status_says("Seccomp_filters:\t8\n"), 12);
}

static void c_nonroot(void) {
    need(setgid(1000) == 0 && setuid(1000) == 0 && getuid() == 1000, 1);
    struct sock_filter allow[] = {RET(SECCOMP_RET_ALLOW)};
    struct sock_fprog p = {1, allow};
    need(fails_with(prctl(PR_SET_SECCOMP, SECCOMP_MODE_FILTER, &p, 0, 0), EACCES), 2);
    need(fails_with(load(allow, 1, 0), EACCES), 3);
    need(prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) == 0 && prctl(PR_GET_NO_NEW_PRIVS, 0, 0, 0, 0) == 1, 4);
    need(prctl(PR_SET_SECCOMP, SECCOMP_MODE_FILTER, &p, 0, 0) == 0, 5);
    need(prctl(PR_GET_SECCOMP, 0, 0, 0, 0) == 2, 6);
    need(status_says("NoNewPrivs:\t1\n") && status_says("Seccomp:\t2\n"), 7);
}

static void c_root(void) {
    struct sock_filter allow[] = {RET(SECCOMP_RET_ALLOW)};
    need(load(allow, 1, 0) == 0, 1);
    need(prctl(PR_GET_NO_NEW_PRIVS, 0, 0, 0, 0) == 0, 2);
    need(prctl(PR_GET_SECCOMP, 0, 0, 0, 0) == 2, 3);
    need(status_says("Seccomp:\t2\n") && status_says("Seccomp_filters:\t1\n") && status_says("NoNewPrivs:\t0\n"), 4);
    need(syscall(SYS_getppid) > 0, 5);
}

static void c_errno(void) {
    need(on(SYS_getppid, SECCOMP_RET_ERRNO | 77, 0) == 0, 1);
    need(fails_with(syscall(SYS_getppid), 77), 2);
    need(on(SYS_uname, SECCOMP_RET_ERRNO | 5000, 0) == 0, 3);
    need(fails_with(syscall(SYS_uname, NULL), 4095), 4);
    int p[2];
    need(pipe2(p, O_NONBLOCK) == 0, 5);
    need(on(SYS_write, SECCOMP_RET_ERRNO | 0, 0) == 0, 6);
    need(syscall(SYS_write, p[1], "x", 1) == 0, 7);
    char c;
    need(fails_with(read(p[0], &c, 1), EAGAIN), 8);
}

static void c_args(void) {
    uintptr_t at = (uintptr_t)cs_getgid_after;
    struct sock_filter f[] = {
        LDW(ARCH),
        BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, AUDIT_ARCH_SELF, 1, 0),
        RET(SECCOMP_RET_KILL_PROCESS),
        BPF_STMT(BPF_LD | BPF_W | BPF_LEN, 0),
        BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, 64, 1, 0),
        RET(SECCOMP_RET_KILL_PROCESS),
        BPF_STMT(BPF_LDX | BPF_W | BPF_LEN, 0),
        BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_X, 64, 1, 0),
        RET(SECCOMP_RET_KILL_PROCESS),
        LDW(NR),
        BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, SYS_close, 0, 5),
        LDW(ARG(0)),
        BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, 999, 0, 1),
        RET(SECCOMP_RET_ERRNO | 61),
        LDW(ARG(0) + 4),
        BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, 0x12345678, 10, 11),
        BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, SYS_getppid, 0, 3),
        LDW(ARG(5)),
        BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, 0xabcdef, 0, 8),
        RET(SECCOMP_RET_ERRNO | 63),
        BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, SYS_getgid, 0, 6),
        LDW(IP),
        BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, (uint32_t)at, 0, 4),
        LDW(IP + 4),
        BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, (uint32_t)(at >> 32), 0, 2),
        RET(SECCOMP_RET_ERRNO | 64),
        RET(SECCOMP_RET_ERRNO | 62),
        RET(SECCOMP_RET_ALLOW),
    };
    need(load(f, LEN(f), 0) == 0, 1);
    need(fails_with(syscall(SYS_close, 999), 61), 2);
    need(fails_with(syscall(SYS_close, 0x1234567800000003L), 62), 3);
    need(fails_with(syscall(SYS_close, 0x12345679000003e7L), 61), 4);
    need(fails_with(syscall(SYS_close, 12345), EBADF), 5);
    need(fails_with(syscall(SYS_getppid, 0, 0, 0, 0, 0, 0xabcdef), 63), 6);
    need(syscall(SYS_getppid, 0, 0, 0, 0, 0, 0x1abcdef) > 0, 7);
    need(cs_getgid() == -64, 8);
    need(syscall(SYS_getgid) == getgid() && syscall(SYS_getgid) >= 0, 9);
}

static void c_alu(void) {
    struct sock_filter f[96];
    int n = 0;
    uint32_t A = 0, X = 0, M[16];
#define I(c, t, e, kk) (f[n++] = (struct sock_filter){(c), (t), (e), (kk)})
#define TRUE_IF(c, kk) (I(BPF_JMP | (c), 1, 0, (kk)), I(BPF_RET | BPF_K, 0, 0, SECCOMP_RET_KILL_PROCESS))
#define FALSE_IF(c, kk) (I(BPF_JMP | (c), 0, 1, (kk)), I(BPF_RET | BPF_K, 0, 0, SECCOMP_RET_KILL_PROCESS))
    I(BPF_LD | BPF_W | BPF_ABS, 0, 0, NR);
    I(BPF_JMP | BPF_JEQ | BPF_K, 1, 0, SYS_getppid);
    I(BPF_RET | BPF_K, 0, 0, SECCOMP_RET_ALLOW);
    I(BPF_LD | BPF_W | BPF_ABS, 0, 0, ARG(0)); A = 1000;
    I(BPF_ST, 0, 0, 0); M[0] = A;
    I(BPF_LDX | BPF_IMM, 0, 0, 3); X = 3;
    I(BPF_ALU | BPF_ADD | BPF_X, 0, 0, 0); A += X;
    I(BPF_ALU | BPF_MUL | BPF_K, 0, 0, 7); A *= 7;
    I(BPF_ALU | BPF_SUB | BPF_K, 0, 0, 5); A -= 5;
    I(BPF_ALU | BPF_DIV | BPF_K, 0, 0, 2); A /= 2;
    I(BPF_ST, 0, 0, 1); M[1] = A;
    I(BPF_LDX | BPF_MEM, 0, 0, 0); X = M[0];
    I(BPF_ALU | BPF_XOR | BPF_X, 0, 0, 0); A ^= X;
    I(BPF_ALU | BPF_OR | BPF_K, 0, 0, 0x100); A |= 0x100;
    I(BPF_ALU | BPF_AND | BPF_K, 0, 0, 0xff0f); A &= 0xff0f;
    I(BPF_ALU | BPF_LSH | BPF_K, 0, 0, 3); A <<= 3;
    I(BPF_ALU | BPF_RSH | BPF_K, 0, 0, 1); A >>= 1;
    I(BPF_ALU | BPF_MOD | BPF_K, 0, 0, 1000); A %= 1000;
    TRUE_IF(BPF_JGT | BPF_K, A - 1);
    FALSE_IF(BPF_JGT | BPF_K, A);
    TRUE_IF(BPF_JGE | BPF_K, A);
    FALSE_IF(BPF_JGE | BPF_K, A + 1);
    TRUE_IF(BPF_JEQ | BPF_K, A);
    TRUE_IF(BPF_JSET | BPF_K, A & -A);
    FALSE_IF(BPF_JSET | BPF_K, ~A);
    I(BPF_ALU | BPF_NEG, 0, 0, 0); A = -A;
    I(BPF_MISC | BPF_TAX, 0, 0, 0); X = A;
    I(BPF_LD | BPF_MEM, 0, 0, 1); A = M[1];
    I(BPF_ALU | BPF_SUB | BPF_X, 0, 0, 0); A -= X;
    I(BPF_STX, 0, 0, 2); M[2] = X;
    I(BPF_LDX | BPF_IMM, 0, 0, 5); X = 5;
    I(BPF_ALU | BPF_MUL | BPF_X, 0, 0, 0); A *= X;
    I(BPF_LDX | BPF_IMM, 0, 0, 7); X = 7;
    I(BPF_ALU | BPF_DIV | BPF_X, 0, 0, 0); A /= X;
    I(BPF_LDX | BPF_IMM, 0, 0, 100000); X = 100000;
    I(BPF_ALU | BPF_MOD | BPF_X, 0, 0, 0); A %= X;
    I(BPF_LDX | BPF_IMM, 0, 0, 0x3c3c); X = 0x3c3c;
    I(BPF_ALU | BPF_OR | BPF_X, 0, 0, 0); A |= X;
    I(BPF_LDX | BPF_IMM, 0, 0, 0xfff0f); X = 0xfff0f;
    I(BPF_ALU | BPF_AND | BPF_X, 0, 0, 0); A &= X;
    I(BPF_LDX | BPF_IMM, 0, 0, 2); X = 2;
    I(BPF_ALU | BPF_LSH | BPF_X, 0, 0, 0); A <<= X;
    I(BPF_LDX | BPF_IMM, 0, 0, 3); X = 3;
    I(BPF_ALU | BPF_RSH | BPF_X, 0, 0, 0); A >>= X;
    I(BPF_ALU | BPF_ADD | BPF_K, 0, 0, 12345); A += 12345;
    I(BPF_MISC | BPF_TAX, 0, 0, 0); X = A;
    TRUE_IF(BPF_JEQ | BPF_X, 0);
    I(BPF_LD | BPF_IMM, 0, 0, 7); A = 7;
    FALSE_IF(BPF_JGT | BPF_X, 0);
    FALSE_IF(BPF_JGE | BPF_X, 0);
    TRUE_IF(BPF_JSET | BPF_X, 0);
    I(BPF_MISC | BPF_TXA, 0, 0, 0); A = X;
    I(BPF_LDX | BPF_MEM, 0, 0, 2); X = M[2];
    I(BPF_ALU | BPF_XOR | BPF_X, 0, 0, 0); A ^= X;
    I(BPF_ALU | BPF_XOR | BPF_K, 0, 0, 0x5a5a); A ^= 0x5a5a;
    I(BPF_JMP | BPF_JA, 0, 0, 1);
    I(BPF_RET | BPF_K, 0, 0, SECCOMP_RET_KILL_PROCESS);
    I(BPF_ALU | BPF_AND | BPF_K, 0, 0, 0x7ff); A &= 0x7ff;
    I(BPF_ALU | BPF_OR | BPF_K, 0, 0, 0x400); A |= 0x400;
    I(BPF_ALU | BPF_OR | BPF_K, 0, 0, SECCOMP_RET_ERRNO);
    I(BPF_RET | BPF_A, 0, 0, 0);
    need(load(f, n, 0) == 0, 1);
    need(fails_with(syscall(SYS_getppid, 1000), (int)A), 2);
    printf("cseccomp: alu filter of %d instructions gave errno %u\n", n, A);
}

static void c_divzero(void) {
    struct sock_filter f[] = {
        LDW(NR),
        BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, SYS_getppid, 0, 3),
        BPF_STMT(BPF_LDX | BPF_IMM, 0),
        BPF_STMT(BPF_ALU | BPF_DIV | BPF_X, 0),
        RET(SECCOMP_RET_ERRNO | 1),
        RET(SECCOMP_RET_ALLOW),
    };
    need(load(f, LEN(f), 0) == 0, 1);
    syscall(SYS_getppid);
    need(0, 2);
}

static void c_allow(void) {
    pid_t parent = getppid();
    struct sock_filter f[] = {RET(SECCOMP_RET_ALLOW)};
    need(load(f, 1, 0) == 0, 1);
    need(syscall(SYS_getppid) == parent, 2);
}

static void c_trap(void) {
    catch_sigsys();
    need(on(SYS_getppid, SECCOMP_RET_TRAP | 0x123, 0) == 0, 1);
    fake = 4242;
    long r = syscall(SYS_getppid, 11, 22, 33, 44, 55, 66);
    need(r == 4242 && traps == 1, 2);
    need(sys_sig == SIGSYS && sys_code == SYS_SECCOMP && sys_errno == 0x123, 3);
        need(sys_nr == SYS_getppid && sys_arch == AUDIT_ARCH_SELF, 4);
    need((unsigned long)sys_addr == sys_pc, 5);
#if defined(__aarch64__)
    need(sys_regs[0] == 11 && sys_regs[1] == 22 && sys_regs[2] == 33 && sys_regs[3] == 44 && sys_regs[4] == 55 && sys_regs[5] == 66 && sys_regs[8] == SYS_getppid, 6);
#else
    // The x86 gregset is ordered R8 first: RDI is REG_RDI, RSI REG_RSI,
    // RDX REG_RDX, R10 REG_R10, R8 REG_R8, R9 REG_R9, and RAX, still
    // holding the number, is REG_RAX.
    {
        int ok6 = sys_regs[REG_RDI] == 11 && sys_regs[REG_RSI] == 22 && sys_regs[REG_RDX] == 33 && sys_regs[REG_R10] == 44 && sys_regs[REG_R8] == 55 && sys_regs[REG_R9] == 66 && sys_regs[REG_RAX] == SYS_getppid;
        if (!ok6) {
            printf("SEEN g0=%lu g1=%lu g3=%lu g8=%lu g9=%lu g12=%lu g13=%lu rcx=%lx rip=%lx (want 55 66 44 11 22 33 110)\n",
                   sys_regs[0], sys_regs[1], sys_regs[3], sys_regs[8], sys_regs[9], sys_regs[12], sys_regs[13], sys_regs[14], sys_pc);
        }
        need(ok6, 6);
    }
#endif
    fake = 4343;
    move_pc = 1;
    r = cs_skip();
    need(r == 4343 && traps == 2, 7);
    need(sys_addr == (void *)cs_skip_after && sys_pc == (unsigned long)cs_skip_after, 8);
    move_pc = 0;
    fake = 99;
    need(cs_skip() == 1 && traps == 3, 9);
}

static void c_trap_default(void) {
    need(on(SYS_getppid, SECCOMP_RET_TRAP, 0) == 0, 1);
    syscall(SYS_getppid);
    need(0, 2);
}

static void c_trap_blocked(void) {
    catch_sigsys();
    sigset_t s;
    sigemptyset(&s);
    sigaddset(&s, SIGSYS);
    sigprocmask(SIG_BLOCK, &s, NULL);
    need(on(SYS_getppid, SECCOMP_RET_TRAP, 0) == 0, 1);
    syscall(SYS_getppid);
    need(0, 2);
}

static volatile int after_call;
static volatile pid_t caller_tid;

static void *call_getppid(void *arg) {
    (void)arg;
    caller_tid = gettid();
    syscall(SYS_getppid);
    after_call = 1;
    return NULL;
}

static void c_kill_process_threads(void) {
    need(on(SYS_getppid, SECCOMP_RET_KILL_PROCESS, 0) == 0, 1);
    pthread_t t;
    need(pthread_create(&t, NULL, call_getppid, NULL) == 0, 2);
    pthread_join(t, NULL);
    need(0, 3);
}

static void c_kill_thread(void) {
    need(on(SYS_getppid, SECCOMP_RET_KILL_THREAD, 0) == 0, 1);
    pthread_t t;
    need(pthread_create(&t, NULL, call_getppid, NULL) == 0, 2);
    need(gone(&caller_tid), 3);
    need(after_call == 0, 4);
    need(syscall(SYS_getpid) > 0, 5);
}

static void c_kill_thread_last(void) {
    need(on(SYS_getppid, SECCOMP_RET_KILL_THREAD, 0) == 0, 1);
    syscall(SYS_getppid);
    need(0, 2);
}

static void c_unknown_action(void) {
    need(on(SYS_getppid, 0x00010000, 0) == 0, 1);
    syscall(SYS_getppid);
    need(0, 2);
}

static void c_log(void) {
    pid_t parent = getppid();
    need(on(SYS_getppid, SECCOMP_RET_LOG, 0) == 0, 1);
    need(syscall(SYS_getppid) == parent, 2);
    need(on(SYS_uname, SECCOMP_RET_ERRNO | 12, SECCOMP_FILTER_FLAG_LOG) == 0, 3);
    need(fails_with(syscall(SYS_uname, NULL), 12), 4);
}

static void c_trace(void) {
    int lowest = dup(0);
    need(lowest >= 0 && close(lowest) == 0, 1);
    need(on(SYS_dup, SECCOMP_RET_TRACE | 5, 0) == 0, 2);
    need(fails_with(syscall(SYS_dup, 0), ENOSYS), 3);
    int next = fcntl(0, F_DUPFD, 0);
    need(next == lowest, 4);
    need(on(SYS_getppid, SECCOMP_RET_USER_NOTIF, 0) == 0, 5);
    need(fails_with(syscall(SYS_getppid), ENOSYS), 6);
}

static void c_stack(void) {
    catch_sigsys();
    need(on(SYS_getppid, SECCOMP_RET_ERRNO | 11, 0) == 0, 1);
    need(fails_with(syscall(SYS_getppid), 11), 2);
    need(on(SYS_uname, SECCOMP_RET_ERRNO | 33, 0) == 0, 3);
    need(on(SYS_getppid, SECCOMP_RET_ERRNO | 22, 0) == 0, 4);
    need(fails_with(syscall(SYS_getppid), 22), 5);
    struct sock_filter allow[] = {RET(SECCOMP_RET_ALLOW)};
    need(load(allow, 1, 0) == 0, 6);
    need(on(SYS_getppid, SECCOMP_RET_LOG, 0) == 0, 7);
    need(fails_with(syscall(SYS_getppid), 22), 8);
    need(fails_with(syscall(SYS_uname, NULL), 33), 9);
    need(on(SYS_getppid, SECCOMP_RET_TRAP | 7, 0) == 0, 10);
    fake = 555;
    need(syscall(SYS_getppid) == 555 && traps == 1 && sys_errno == 7, 11);
    need(on(SYS_getppid, SECCOMP_RET_TRACE, 0) == 0, 12);
    need(syscall(SYS_getppid) == 555 && traps == 2, 13);
    need(status_says("Seccomp_filters:\t7\n"), 14);
    need(on(SYS_getppid, SECCOMP_RET_KILL_THREAD, 0) == 0, 15);
    need(fails_with(syscall(SYS_uname, NULL), 33), 16);
    syscall(SYS_getppid);
    need(0, 17);
}

static void *check_inherited(void *arg) {
    *(int *)arg = fails_with(syscall(SYS_getppid), 44) && prctl(PR_GET_SECCOMP, 0, 0, 0, 0) == 2 && prctl(PR_GET_NO_NEW_PRIVS, 0, 0, 0, 0) == 1;
    return NULL;
}

static void c_inherit(void) {
    need(prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) == 0, 1);
    need(on(SYS_getppid, SECCOMP_RET_ERRNO | 44, 0) == 0, 2);
    fflush(stdout);
    int p[2];
    need(pipe(p) == 0, 3);
    pid_t kid = fork();
    if (kid == 0) {
        char c;
        read(p[0], &c, 1);
        int ok = fails_with(syscall(SYS_getppid), 44) && prctl(PR_GET_SECCOMP, 0, 0, 0, 0) == 2 && prctl(PR_GET_NO_NEW_PRIVS, 0, 0, 0, 0) == 1 && status_says("Seccomp:\t2\n") && status_says("Seccomp_filters:\t1\n") && status_says("NoNewPrivs:\t1\n");
        _exit(ok ? 0 : 1);
    }
    need(other_status_says(kid, "Seccomp:\t2\n") && other_status_says(kid, "NoNewPrivs:\t1\n"), 4);
    write(p[1], "g", 1);
    int st;
    waitpid(kid, &st, 0);
    need(exited_with(st, 0), 5);
    int ok = 0;
    pthread_t t;
    need(pthread_create(&t, NULL, check_inherited, &ok) == 0 && pthread_join(t, NULL) == 0 && ok, 6);
    char *args[] = {"cseccomp.app", "exec-check", NULL};
    execve(SELF, args, environ);
    need(0, 7);
}

static int exec_check(void) {
    int ok = fails_with(syscall(SYS_getppid), 44) && prctl(PR_GET_SECCOMP, 0, 0, 0, 0) == 2 && prctl(PR_GET_NO_NEW_PRIVS, 0, 0, 0, 0) == 1 && status_says("Seccomp:\t2\n") && status_says("Seccomp_filters:\t1\n") && status_says("NoNewPrivs:\t1\n");
    printf("cseccomp: after exec the filter is %s\n", ok ? "still there" : "MISSING");
    fflush(stdout);
    return ok ? 0 : 9;
}

static void c_shell_refused(void) {
    need(on(SYS_getppid, SECCOMP_RET_ERRNO | 1, 0) == 0, 1);
    char *args[] = {"ls", "/", NULL};
    execve("/bin/ls", args, environ);
    need(errno == EACCES, 2);
}

struct sync_thread {
    pthread_t t;
    int go[2];
    int nnp_before, nnp_after, getppid_errno, mode;
};

static volatile int sync_started;

static void *sync_worker(void *arg) {
    struct sync_thread *s = arg;
    s->nnp_before = prctl(PR_GET_NO_NEW_PRIVS, 0, 0, 0, 0);
    __atomic_add_fetch(&sync_started, 1, __ATOMIC_SEQ_CST);
    char c;
    read(s->go[0], &c, 1);
    s->nnp_after = prctl(PR_GET_NO_NEW_PRIVS, 0, 0, 0, 0);
    s->mode = prctl(PR_GET_SECCOMP, 0, 0, 0, 0);
    errno = 0;
    syscall(SYS_getppid);
    s->getppid_errno = errno;
    return NULL;
}

static void c_tsync(void) {
    struct sync_thread s[3];
    for (int k = 0; k < 3; k++) {
        need(pipe(s[k].go) == 0, 1);
        need(pthread_create(&s[k].t, NULL, sync_worker, &s[k]) == 0, 2);
    }
    while (__atomic_load_n(&sync_started, __ATOMIC_SEQ_CST) < 3) usleep(1000);
    usleep(50000);
    need(prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) == 0, 3);
    need(on(SYS_getppid, SECCOMP_RET_ERRNO | 55, SECCOMP_FILTER_FLAG_TSYNC) == 0, 4);
    for (int k = 0; k < 3; k++) write(s[k].go[1], "g", 1);
    for (int k = 0; k < 3; k++) {
        pthread_join(s[k].t, NULL);
        need(s[k].nnp_before == 0 && s[k].nnp_after == 1, 10 + k);
        need(s[k].mode == 2 && s[k].getppid_errno == 55, 20 + k);
    }
}

static volatile int own_ready, own_done;
static volatile pid_t own_tid;

static void *own_filter(void *arg) {
    int *go = arg;
    own_tid = gettid();
    own_ready = on(SYS_uname, SECCOMP_RET_ERRNO | 56, 0) == 0 ? 1 : -1;
    char c;
    read(go[0], &c, 1);
    own_done = fails_with(syscall(SYS_uname, NULL), 56) ? 1 : -1;
    return NULL;
}

static void c_tsync_conflict(void) {
    int go[2];
    need(pipe(go) == 0, 1);
    pthread_t t;
    need(pthread_create(&t, NULL, own_filter, go) == 0, 2);
    while (!own_ready) usleep(1000);
    need(own_ready == 1, 3);
    long r = on(SYS_getppid, SECCOMP_RET_ERRNO | 57, SECCOMP_FILTER_FLAG_TSYNC);
    need(r == own_tid, 4);
    need(fails_with(on(SYS_getppid, SECCOMP_RET_ERRNO | 57, SECCOMP_FILTER_FLAG_TSYNC | SECCOMP_FILTER_FLAG_TSYNC_ESRCH), ESRCH), 5);
    need(prctl(PR_GET_SECCOMP, 0, 0, 0, 0) == 0 && syscall(SYS_getppid) > 0, 6);
    write(go[1], "g", 1);
    pthread_join(t, NULL);
    need(own_done == 1, 7);
    need(on(SYS_getppid, SECCOMP_RET_ERRNO | 57, SECCOMP_FILTER_FLAG_TSYNC) == 0, 8);
    need(fails_with(syscall(SYS_getppid), 57), 9);
}

static volatile int later_uname, later_getppid;

static void *ancestor_worker(void *arg) {
    int *go = arg;
    char c;
    read(go[0], &c, 1);
    later_uname = fails_with(syscall(SYS_uname, NULL), 58);
    later_getppid = fails_with(syscall(SYS_getppid), 59);
    return NULL;
}

static void c_tsync_ancestor(void) {
    int go[2];
    need(pipe(go) == 0, 1);
    pthread_t t;
    need(pthread_create(&t, NULL, ancestor_worker, go) == 0, 2);
    need(on(SYS_getpgid, SECCOMP_RET_ERRNO | 60, SECCOMP_FILTER_FLAG_TSYNC) == 0, 3);
    need(on(SYS_uname, SECCOMP_RET_ERRNO | 58, 0) == 0, 4);
    need(on(SYS_getppid, SECCOMP_RET_ERRNO | 59, SECCOMP_FILTER_FLAG_TSYNC) == 0, 5);
    write(go[1], "g", 1);
    pthread_join(t, NULL);
    need(later_uname && later_getppid, 6);
}

static volatile pid_t strict_tid;

static void *strict_worker(void *arg) {
    int *go = arg;
    strict_tid = gettid();
    if (prctl(PR_SET_SECCOMP, SECCOMP_MODE_STRICT, 0, 0, 0) != 0) return NULL;
    own_ready = 1;
    char c;
    syscall(SYS_read, go[0], &c, 1);
    syscall(SYS_write, go[3], "s", 1);
    syscall(SYS_exit, 0);
    return NULL;
}

static void c_tsync_strict(void) {
    int go[4];
    need(pipe(go) == 0 && pipe(go + 2) == 0, 1);
    int pass[4] = {go[0], go[1], go[2], go[3]};
    pthread_t t;
    need(pthread_create(&t, NULL, strict_worker, pass) == 0, 2);
    while (!own_ready) usleep(1000);
    usleep(50000);
    long r = on(SYS_getppid, SECCOMP_RET_ERRNO | 57, SECCOMP_FILTER_FLAG_TSYNC);
    need(r > 0 && r != gettid(), 3);
    need(prctl(PR_GET_SECCOMP, 0, 0, 0, 0) == 0, 4);
    write(go[1], "g", 1);
    char c = 0;
    need(read(go[2], &c, 1) == 1 && c == 's', 5);
    need(gone(&strict_tid), 6);
}

static int strict_out[2];

static void c_strict_prctl(void) {
    need(prctl(PR_SET_SECCOMP, SECCOMP_MODE_STRICT, 0, 0, 0) == 0, 1);
    syscall(SYS_write, strict_out[1], "w", 1);
    syscall(SYS_getppid);
    syscall(SYS_write, strict_out[1], "!", 1);
    syscall(SYS_exit, 3);
}

static void c_strict_exit(void) {
    need(sc(SECCOMP_SET_MODE_STRICT, 0, NULL) == 0, 1);
    syscall(SYS_exit, 7);
}

static void c_strict_exit_group(void) {
    need(sc(SECCOMP_SET_MODE_STRICT, 0, NULL) == 0, 1);
    syscall(SYS_exit_group, 7);
}

static volatile int usr1;
static int strict_in;

static void on_usr1(int sig) {
    (void)sig;
    usr1++;
}

static void c_strict_signal(void) {
    struct sigaction sa;
    memset(&sa, 0, sizeof sa);
    sa.sa_handler = on_usr1;
    sigaction(SIGUSR1, &sa, NULL);
    need(prctl(PR_SET_SECCOMP, SECCOMP_MODE_STRICT, 0, 0, 0) == 0, 1);
    syscall(SYS_write, strict_out[1], "r", 1);
    char c;
    long r = syscall(SYS_read, strict_in, &c, 1);
    syscall(SYS_write, strict_out[1], r == -1 && errno == EINTR && usr1 == 1 ? "i" : "x", 1);
    syscall(SYS_exit, 0);
}

static void c_strict_after_filter(void) {
    struct sock_filter allow[] = {RET(SECCOMP_RET_ALLOW)};
    need(load(allow, 1, 0) == 0, 1);
    need(fails_with(prctl(PR_SET_SECCOMP, SECCOMP_MODE_STRICT, 0, 0, 0), EINVAL), 2);
    need(fails_with(sc(SECCOMP_SET_MODE_STRICT, 0, NULL), EINVAL), 3);
}

static void t_strict(void) {
    int st;
    char buf[8] = {0};
    need(pipe(strict_out) == 0, 90);
    st = child(c_strict_prctl);
    ssize_t n = read(strict_out[0], buf, sizeof buf);
    check(killed_by(st, SIGKILL) && n == 1 && buf[0] == 'w', "strict mode: write works, getppid kills with SIGKILL");
    check(exited_with(child(c_strict_exit), 7), "strict mode by seccomp(): exit works");
    check(killed_by(child(c_strict_exit_group), SIGKILL), "strict mode: exit_group kills with SIGKILL");
    close(strict_out[0]);
    close(strict_out[1]);
    int in[2];
    need(pipe(in) == 0 && pipe(strict_out) == 0, 91);
    strict_in = in[0];
    fflush(stdout);
    pid_t kid = fork();
    if (kid == 0) {
        c_strict_signal();
        _exit(0);
    }
    n = read(strict_out[0], buf, 1);
    usleep(200000);
    kill(kid, SIGUSR1);
    n += read(strict_out[0], buf + 1, 1);
    waitpid(kid, &st, 0);
    check(exited_with(st, 0) && n == 2 && buf[0] == 'r' && buf[1] == 'i', "strict mode: a signal handler returns through rt_sigreturn");
    close(in[0]);
    close(in[1]);
    close(strict_out[0]);
    close(strict_out[1]);
    check(exited_with(child(c_strict_after_filter), 0), "strict mode after a filter answers EINVAL");
}

static long now_ns(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec * 1000000000L + t.tv_nsec;
}

static int kernel_time(long *calls, long *us) {
    static char buf[65536];
    int fd = open("/proc/bramble/speed", O_RDONLY);
    if (fd < 0) return 0;
    long got = 0, r;
    while (got < (long)sizeof buf - 1 && (r = read(fd, buf + got, sizeof buf - 1 - got)) > 0) got += r;
    close(fd);
    buf[got] = 0;
    char *at = strstr(buf, "\ncall 173 ");
    *calls = *us = 0;
    return at && sscanf(at, "\ncall 173 %ld %ld", calls, us) == 2;
}

struct cost {
    long wall, kernel;
};

static struct cost per_call(long n) {
    struct cost c = {0, -1};
    long n0, u0, n1, u1;
    int counted = kernel_time(&n0, &u0);
    for (int round = 0; round < 3; round++) {
        long t0 = now_ns();
        for (long i = 0; i < n; i++) syscall(SYS_getppid, 0);
        long ns = (now_ns() - t0) / n;
        if (round == 0 || ns < c.wall) c.wall = ns;
    }
    if (counted && kernel_time(&n1, &u1) && n1 > n0) c.kernel = (u1 - u0) * 1000 / (n1 - n0);
    return c;
}

static int bench_pipe[2];

static void bench_filter(int cached) {
    struct sock_filter f[50];
    int n = 0;
    f[n++] = (struct sock_filter)LDW(ARCH);
    f[n++] = (struct sock_filter)BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, AUDIT_ARCH_SELF, 1, 0);
    f[n++] = (struct sock_filter)RET(SECCOMP_RET_KILL_PROCESS);
    f[n++] = (struct sock_filter)LDW(NR);
    while (n < 46) {
        int nr = 300 + n;
        f[n] = (struct sock_filter)BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, nr, 49 - (n + 1), 0);
        n++;
    }
    if (cached) {
        f[n] = (struct sock_filter)BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, 400, 49 - (n + 1), 0);
        n++;
        f[n] = (struct sock_filter)BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, 401, 49 - (n + 1), 0);
        n++;
    } else {
        f[n++] = (struct sock_filter)LDW(ARG(0));
        f[n] = (struct sock_filter)BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, 0x7fffffff, 49 - (n + 1), 0);
        n++;
    }
    f[n++] = (struct sock_filter)RET(SECCOMP_RET_ALLOW);
    f[n++] = (struct sock_filter)RET(SECCOMP_RET_ERRNO | 1);
    need(n == 50 && load(f, n, 0) == 0, 1);
}

static void bench_child(int filters, int cached) {
    long n = atol(getenv("CSECCOMP_N"));
    for (int k = 0; k < filters; k++) bench_filter(cached);
    struct cost c = per_call(n);
    write(bench_pipe[1], &c, sizeof c);
}

static void c_bench_args(void) {
    bench_child(1, 0);
}

static void c_bench_cached(void) {
    bench_child(1, 1);
}

static void c_bench_stack(void) {
    bench_child(4, 0);
}

static int bench(long n) {
    char num[32];
    snprintf(num, sizeof num, "%ld", n);
    setenv("CSECCOMP_N", num, 1);
    if (pipe(bench_pipe) != 0) return 1;
    struct cost base = per_call(n), args = {-1, -1}, cached = {-1, -1}, stack = {-1, -1};
    if (exited_with(child(c_bench_args), 0)) read(bench_pipe[0], &args, sizeof args);
    if (exited_with(child(c_bench_cached), 0)) read(bench_pipe[0], &cached, sizeof cached);
    if (exited_with(child(c_bench_stack), 0)) read(bench_pipe[0], &stack, sizeof stack);
    struct cost after = per_call(n);
    printf("cseccomp bench: %ld calls of getppid x 3; in the kernel (from /proc/bramble/speed) and wall time, best of 3\n", n);
    printf("cseccomp bench: no filter: kernel %ld ns, wall %ld ns; again after: kernel %ld ns, wall %ld ns\n", base.kernel, base.wall, after.kernel, after.wall);
    printf("cseccomp bench: 50-instruction filter that reads an argument (49 run per call): kernel %ld ns (%+ld), wall %ld ns\n", args.kernel, args.kernel - base.kernel, args.wall);
    printf("cseccomp bench: 50-instruction filter on the number only (allowed from the cache): kernel %ld ns (%+ld), wall %ld ns\n", cached.kernel, cached.kernel - base.kernel, cached.wall);
    printf("cseccomp bench: 4 stacked 50-instruction filters that read an argument: kernel %ld ns (%+ld), wall %ld ns\n", stack.kernel, stack.kernel - base.kernel, stack.wall);
    printf("cseccomp bench: done\n");
    return base.kernel < 0 || args.kernel < 0 || cached.kernel < 0 || stack.kernel < 0;
}

int main(int argc, char **argv) {
    setvbuf(stdout, NULL, _IOLBF, 0);
    if (argc > 1 && strcmp(argv[1], "exec-check") == 0) return exec_check();
    if (argc > 1 && strcmp(argv[1], "bench") == 0) return bench(argc > 2 ? atol(argv[2]) : 100000);
    t_before();
    t_probes();
    t_validator();
    check(exited_with(child(c_big), 0), "7 filters of 4096 instructions stack, an 8th answers ENOMEM; scratch stores on both paths pass");
    check(exited_with(child(c_nonroot), 0), "a non-root process needs no_new_privs: EACCES without it, a filter with it");
    check(exited_with(child(c_root), 0), "root may install a filter without no_new_privs");
    check(exited_with(child(c_allow), 0), "allow runs the call");
    check(exited_with(child(c_errno), 0), "errno returns the data as errno, clamps it to 4095, and errno 0 skips the call");
    check(exited_with(child(c_args), 0), "the filter sees arch, length, the number, all six arguments in both halves and the pc after svc");
    check(exited_with(child(c_alu), 0), "every load, store, ALU, jump and return instruction with scratch memory and A and X");
    check(killed_by(child(c_divzero), SIGSYS), "dividing by a zero X returns 0, which kills with SIGSYS");
    check(exited_with(child(c_trap), 0), "trap: SIGSYS with SYS_SECCOMP, si_errno, si_call_addr, si_syscall, si_arch; the handler fakes x0 and moves the pc");
    check(killed_by(child(c_trap_default), SIGSYS), "trap with SIGSYS at its default action kills with SIGSYS");
    check(killed_by(child(c_trap_blocked), SIGSYS), "trap with SIGSYS blocked kills with SIGSYS");
    check(killed_by(child(c_kill_process_threads), SIGSYS), "kill_process from a second thread kills the whole process with SIGSYS");
    check(exited_with(child(c_kill_thread), 0), "kill_thread ends only the calling thread");
    check(killed_by(child(c_kill_thread_last), SIGSYS), "kill_thread in the only thread kills the process with SIGSYS");
    check(killed_by(child(c_unknown_action), SIGSYS), "an unknown action kills the process");
    check(exited_with(child(c_log), 0), "log runs the call; FLAG_LOG logs an errno");
    check(exited_with(child(c_trace), 0), "trace without a tracer and user_notif without a listener answer ENOSYS and skip the call");
    check(killed_by(child(c_stack), SIGSYS), "7 stacked filters: the most restrictive action wins (kill > trap > errno > trace > log > allow), the newest on a tie");
    check(exited_with(child(c_inherit), 0), "filters and no_new_privs pass to forked children, new threads and across execve; /proc/PID/status of the child shows them");
    check(exited_with(child(c_shell_refused), 0), "a filtered process may not exec a kernel shell command");
    check(exited_with(child(c_tsync), 0), "TSYNC puts the filter and no_new_privs on 3 running threads");
    check(exited_with(child(c_tsync_conflict), 0), "TSYNC against a thread with its own filter answers its tid, or ESRCH with TSYNC_ESRCH, and attaches nothing");
    check(exited_with(child(c_tsync_ancestor), 0), "TSYNC succeeds when a thread's filters are an ancestor of the caller's");
    own_ready = 0;
    check(exited_with(child(c_tsync_strict), 0), "TSYNC against a strict-mode thread answers its tid");
    t_strict();
    printf("cseccomp: %d checks, %d failed\n", checks, failures);
    if (!failures) printf("cseccomp: all ok\n");
    return failures != 0;
}
