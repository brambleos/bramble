#define _GNU_SOURCE
#include <elf.h>
#include <errno.h>
#include <pthread.h>
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/auxv.h>
#include <sys/mman.h>
#include <sys/prctl.h>
#include <sys/ptrace.h>
#include <sys/resource.h>
#include <sys/syscall.h>
#include <sys/uio.h>
#include <sys/user.h>
#include <sys/wait.h>
#include <ucontext.h>
#include <unistd.h>

static volatile int go;
static volatile long marker = 0x1234;
static volatile long spinning;
static int failed;
/* The Wyse bases the child announces for the debugger's view (x86_64 only):
   its thread pointer from rdfsbase, and a GS base it writes itself. */
static volatile unsigned long child_fs, child_gs, child_gs_after;
#define CHILD_GS 0x00005A5A12340000ul
#define CHILD_GS_SET 0x00005A5A12350000ul
/* How far past the breakpoint instruction the program stops. */
#if defined(__aarch64__)
#define TRAP_LENGTH 0
#else
#define TRAP_LENGTH 1
#endif

static void check(int good, const char *what)
{
    printf("%s %s\n", good ? "ok" : "FAIL", what);
    fflush(stdout);
    if (!good)
        failed++;
}

static int wait_for(pid_t pid)
{
    int status = 0;
    if (waitpid(pid, &status, __WALL) != pid)
        return -1;
    return status;
}

static int next_event(pid_t pid)
{
    for (;;) {
        int status = wait_for(pid);
        if (status == -1 || !WIFSTOPPED(status) || WSTOPSIG(status) == SIGTRAP || (WSTOPSIG(status) & 0x80))
            return status;
        ptrace(PTRACE_CONT, pid, 0, WSTOPSIG(status));
    }
}

static int regs_of(pid_t pid, struct user_regs_struct *regs)
{
    struct iovec iov = { regs, sizeof *regs };
    return ptrace(PTRACE_GETREGSET, pid, NT_PRSTATUS, &iov) == 0 && iov.iov_len == sizeof *regs;
}

static unsigned long pc_of(pid_t pid)
{
    struct user_regs_struct regs;
#if defined(__aarch64__)
    return regs_of(pid, &regs) ? regs.pc : 0;
#else
    return regs_of(pid, &regs) ? regs.rip : 0;
#endif
}

static int code_of(pid_t pid)
{
    siginfo_t si;
    memset(&si, 0, sizeof si);
    if (ptrace(PTRACE_GETSIGINFO, pid, 0, &si) != 0)
        return -1;
    return si.si_code;
}

static long __attribute__((noinline)) probe(void)
{
    return syscall(SYS_getpid);
}

static void on_usr1(int sig)
{
    (void)sig;
    _exit(7);
}

static void child(void)
{
#if !defined(__aarch64__)
    unsigned long fs, gs;
    __asm__ volatile("rdfsbase %0" : "=r"(fs));
    __asm__ volatile("wrgsbase %0" : : "r"(CHILD_GS));
    __asm__ volatile("rdgsbase %0" : "=r"(gs));
    child_fs = fs;
    child_gs = gs;
#endif
    while (!go)
        ;
    probe();
#if !defined(__aarch64__)
    {
        unsigned long v;
        __asm__ volatile("rdgsbase %0" : "=r"(v));
        child_gs_after = v;
    }
#endif
    pid_t kid = fork();
    if (kid == 0)
        _exit(5);
    int status;
    waitpid(kid, &status, 0);
    execl("/usr/bin/hello", "hello", (char *)0);
    _exit(1);
}

static void seized(void)
{
    pid_t c = fork();
    if (c == 0)
        child();
    usleep(50000);
    check(ptrace(PTRACE_SEIZE, c, 0, PTRACE_O_TRACESYSGOOD | PTRACE_O_TRACEEXEC | PTRACE_O_TRACEFORK) == 0, "PTRACE_SEIZE");
    check(ptrace(PTRACE_INTERRUPT, c, 0, 0) == 0, "PTRACE_INTERRUPT");
    int st = wait_for(c);
    check(WIFSTOPPED(st) && WSTOPSIG(st) == SIGTRAP && st >> 16 == PTRACE_EVENT_STOP, "the interrupt stop is PTRACE_EVENT_STOP");

    struct user_regs_struct regs;
#if defined(__aarch64__)
    check(regs_of(c, &regs) && regs.pc != 0 && regs.sp != 0, "PTRACE_GETREGSET NT_PRSTATUS");
#else
    check(regs_of(c, &regs) && regs.rip != 0 && regs.rsp != 0, "PTRACE_GETREGSET NT_PRSTATUS");
#endif
#if defined(__aarch64__)
    unsigned char fp[528];
    struct iovec iov = { fp, sizeof fp };
    check(ptrace(PTRACE_GETREGSET, c, NT_FPREGSET, &iov) == 0 && iov.iov_len == sizeof fp, "PTRACE_GETREGSET NT_FPREGSET");
    unsigned long x19 = regs.regs[19];
    regs.regs[19] = 0x1919;
    iov.iov_base = &regs;
    iov.iov_len = sizeof regs;
    check(ptrace(PTRACE_SETREGSET, c, NT_PRSTATUS, &iov) == 0 && regs_of(c, &regs) && regs.regs[19] == 0x1919, "PTRACE_SETREGSET NT_PRSTATUS");
    regs.regs[19] = x19;
#else
    unsigned char fp[2048];
    struct iovec iov = { fp, sizeof fp };
    check(ptrace(PTRACE_GETREGSET, c, NT_FPREGSET, &iov) == 0 && iov.iov_len > 0 && iov.iov_len <= sizeof fp, "PTRACE_GETREGSET NT_FPREGSET");
    unsigned long x12 = regs.r12;
    regs.r12 = 0x1212;
    iov.iov_base = &regs;
    iov.iov_len = sizeof regs;
    check(ptrace(PTRACE_SETREGSET, c, NT_PRSTATUS, &iov) == 0 && regs_of(c, &regs) && regs.r12 == 0x1212, "PTRACE_SETREGSET NT_PRSTATUS");
    regs.r12 = x12;
    /* The debugger's view of the bases: the child's own FS base (its thread
       pointer) and the GS base it wrote itself, both read back through
       GETREGSET; then a non-canonical value for either is refused with EIO,
       the frame keeping what it had (the exit would load it in ring 0). */
    unsigned long cfs = (unsigned long)ptrace(PTRACE_PEEKDATA, c, (void *)&child_fs, 0);
    unsigned long cgs = (unsigned long)ptrace(PTRACE_PEEKDATA, c, (void *)&child_gs, 0);
    check(regs_of(c, &regs) && cfs != 0 && regs.fs_base == cfs && cgs == CHILD_GS && regs.gs_base == cgs,
          "PTRACE_GETREGSET shows the real fs_base and gs_base");
    unsigned long gs_good = regs.gs_base, fs_good = regs.fs_base;
    regs.gs_base = 0x8000000000000000ul;
    iov.iov_base = &regs;
    iov.iov_len = sizeof regs;
    errno = 0;
    int gs_refused = ptrace(PTRACE_SETREGSET, c, NT_PRSTATUS, &iov) == -1 && errno == EIO;
    check(gs_refused && regs_of(c, &regs) && regs.gs_base == gs_good,
          "a non-canonical gs_base is refused with EIO");
    regs.fs_base = 0x8000000000000000ul;
    iov.iov_base = &regs;
    iov.iov_len = sizeof regs;
    errno = 0;
    int fs_refused = ptrace(PTRACE_SETREGSET, c, NT_PRSTATUS, &iov) == -1 && errno == EIO;
    check(fs_refused && regs_of(c, &regs) && regs.fs_base == fs_good,
          "a non-canonical fs_base is refused with EIO");
    /* A canonical write is accepted and taken: the child reads the new GS
       base back with RDGSBASE after its next system call. */
    regs.fs_base = fs_good;
    regs.gs_base = CHILD_GS_SET;
    iov.iov_base = &regs;
    iov.iov_len = sizeof regs;
    check(ptrace(PTRACE_SETREGSET, c, NT_PRSTATUS, &iov) == 0 && regs_of(c, &regs) && regs.gs_base == CHILD_GS_SET,
          "a canonical gs_base is accepted and kept");
    /* POKEUSER's data is the word itself, not a pointer to it (ptrace(2):
       "Copy the word data to offset addr", as POKEDATA). Write the child's
       FS base word (offset 21 * 8 of the register image) to a new canonical
       value, read it back with PEEKUSER and GETREGSET, then put the real
       base back before the child runs again. */
    {
        unsigned long fsw = 21 * 8;
        unsigned long other = 0x00007f0000000000ul;
        errno = 0;
        int put = ptrace(PTRACE_POKEUSER, c, (void *)fsw, (void *)other) == 0;
        errno = 0;
        long peek = ptrace(PTRACE_PEEKUSER, c, (void *)fsw, 0);
        check(put && peek == (long)other && regs_of(c, &regs) && regs.fs_base == other,
              "PTRACE_POKEUSER writes the word itself, read back with PEEKUSER and GETREGSET");
        ptrace(PTRACE_POKEUSER, c, (void *)fsw, (void *)fs_good);
        check(regs_of(c, &regs) && regs.fs_base == fs_good, "PTRACE_POKEUSER puts the fs_base back");
    }
#endif
    iov.iov_base = &regs;
    iov.iov_len = sizeof regs;
    ptrace(PTRACE_SETREGSET, c, NT_PRSTATUS, &iov);

    errno = 0;
    long v = ptrace(PTRACE_PEEKDATA, c, &marker, 0);
    check(errno == 0 && v == 0x1234, "PTRACE_PEEKDATA");
    long buf = 0;
    struct iovec local = { &buf, sizeof buf }, remote = { (void *)&marker, sizeof marker };
    check(process_vm_readv(c, &local, 1, &remote, 1, 0) == sizeof buf && buf == 0x1234, "process_vm_readv");
    buf = 0x5678;
    check(process_vm_writev(c, &local, 1, &remote, 1, 0) == sizeof buf && ptrace(PTRACE_PEEKDATA, c, &marker, 0) == 0x5678, "process_vm_writev");

    unsigned long before = pc_of(c);
    ptrace(PTRACE_SINGLESTEP, c, 0, 0);
    st = wait_for(c);
    check(WIFSTOPPED(st) && WSTOPSIG(st) == SIGTRAP && code_of(c) == TRAP_TRACE && pc_of(c) != before, "PTRACE_SINGLESTEP moves one instruction and stops with TRAP_TRACE");

    long text = ptrace(PTRACE_PEEKTEXT, c, (void *)probe, 0);
#if defined(__aarch64__)
    long brk = (text & ~0xffffffffL) | 0xd4200000L;
#else
    // int3 is one byte on x86; only the first byte of the word changes
    long brk = (text & ~0xffL) | 0xCC;
#endif
    check(ptrace(PTRACE_POKETEXT, c, (void *)probe, brk) == 0 && ptrace(PTRACE_PEEKTEXT, c, (void *)probe, 0) == brk, "PTRACE_POKETEXT writes into the read-only text");
    long word = ptrace(PTRACE_PEEKDATA, c, (void *)&go, 0);
    check(ptrace(PTRACE_POKEDATA, c, (void *)&go, (word & ~0xffffffffL) | 1) == 0, "PTRACE_POKEDATA");
    ptrace(PTRACE_CONT, c, 0, 0);
    st = wait_for(c);
#ifndef TRAP_BRKPT
#define TRAP_BRKPT 0 // the x86 int3 stop has no si_code
#endif
#if defined(__aarch64__)
    check(WIFSTOPPED(st) && WSTOPSIG(st) == SIGTRAP && code_of(c) == TRAP_BRKPT && pc_of(c) == (unsigned long)probe, "the planted brk stops with TRAP_BRKPT at the function");
    ptrace(PTRACE_POKETEXT, c, (void *)probe, text);
#else
    /* x86_64: the #BP frame keeps the hardware rip, one past the INT3 byte, and
       the breakpoint's si_code is SI_KERNEL, as Linux's x86 reports it (gdb
       recognizes a software breakpoint by it). A tracer does what gdb does:
       expect breakpoint + 1, put the original byte back and set pc back by
       one with SETREGSET, then carry on. */
    check(WIFSTOPPED(st) && WSTOPSIG(st) == SIGTRAP && code_of(c) == SI_KERNEL && pc_of(c) == (unsigned long)probe + 1, "the planted int3 stops with SIGTRAP at the function, pc one past the byte");
    ptrace(PTRACE_POKETEXT, c, (void *)probe, text);
    if (regs_of(c, &regs)) {
        regs.rip = (unsigned long)probe;
        iov.iov_base = &regs;
        iov.iov_len = sizeof regs;
        check(ptrace(PTRACE_SETREGSET, c, NT_PRSTATUS, &iov) == 0 && regs_of(c, &regs) && regs.rip == (unsigned long)probe, "SETREGSET puts pc back on the restored instruction");
    } else {
        check(0, "SETREGSET puts pc back on the restored instruction");
    }
#endif

    ptrace(PTRACE_SYSCALL, c, 0, 0);
    st = wait_for(c);
#if defined(__aarch64__)
    check(WIFSTOPPED(st) && WSTOPSIG(st) == (SIGTRAP | 0x80) && regs_of(c, &regs) && regs.regs[8] == SYS_getpid, "PTRACE_SYSCALL entry stop with PTRACE_O_TRACESYSGOOD");
    ptrace(PTRACE_SYSCALL, c, 0, 0);
    st = wait_for(c);
    check(WIFSTOPPED(st) && WSTOPSIG(st) == (SIGTRAP | 0x80) && regs_of(c, &regs) && regs.regs[0] == (unsigned long)c, "PTRACE_SYSCALL exit stop with the result");
#else
    check(WIFSTOPPED(st) && WSTOPSIG(st) == (SIGTRAP | 0x80) && regs_of(c, &regs) && regs.orig_rax == SYS_getpid, "PTRACE_SYSCALL entry stop with PTRACE_O_TRACESYSGOOD");
    ptrace(PTRACE_SYSCALL, c, 0, 0);
    st = wait_for(c);
    check(WIFSTOPPED(st) && WSTOPSIG(st) == (SIGTRAP | 0x80) && regs_of(c, &regs) && regs.rax == (unsigned long)c, "PTRACE_SYSCALL exit stop with the result");
#endif

    ptrace(PTRACE_CONT, c, 0, 0);
    st = next_event(c);
    unsigned long msg = 0;
    ptrace(PTRACE_GETEVENTMSG, c, 0, &msg);
    check(st >> 8 == (SIGTRAP | (PTRACE_EVENT_FORK << 8)) && msg > 0, "PTRACE_EVENT_FORK with the new pid in GETEVENTMSG");
#if !defined(__aarch64__)
    check((unsigned long)ptrace(PTRACE_PEEKDATA, c, (void *)&child_gs_after, 0) == CHILD_GS_SET,
          "the gs_base the debugger set is what the program reads");
#endif
    int kst = wait_for((pid_t)msg);
    check(WIFSTOPPED(kst) && kst >> 16 == PTRACE_EVENT_STOP, "the forked child starts traced and stopped");
    ptrace(PTRACE_DETACH, (pid_t)msg, 0, 0);
    ptrace(PTRACE_CONT, c, 0, 0);
    st = next_event(c);
    msg = 0;
    ptrace(PTRACE_GETEVENTMSG, c, 0, &msg);
    check(st >> 8 == (SIGTRAP | (PTRACE_EVENT_EXEC << 8)) && msg == (unsigned long)c, "PTRACE_EVENT_EXEC");
    ptrace(PTRACE_CONT, c, 0, 0);
    st = next_event(c);
    check(WIFEXITED(st) && WEXITSTATUS(st) == 0, "the exit is reported to the tracer");
}

static void *worker(void *arg)
{
    return arg;
}

static void cloned(void)
{
    pid_t c = fork();
    if (c == 0) {
        ptrace(PTRACE_TRACEME, 0, 0, 0);
        raise(SIGUSR2);
        pthread_t t;
        pthread_create(&t, 0, worker, 0);
        pthread_join(t, 0);
        _exit(4);
    }
    int st = wait_for(c);
    ptrace(PTRACE_SETOPTIONS, c, 0, PTRACE_O_TRACECLONE);
    ptrace(PTRACE_CONT, c, 0, 0);
    st = wait_for(c);
    unsigned long tid = 0;
    ptrace(PTRACE_GETEVENTMSG, c, 0, &tid);
    check(st >> 8 == (SIGTRAP | (PTRACE_EVENT_CLONE << 8)) && tid > 0 && tid != (unsigned long)c, "PTRACE_EVENT_CLONE with the new thread in GETEVENTMSG");
    int ts = wait_for((pid_t)tid);
    check(WIFSTOPPED(ts) && WSTOPSIG(ts) == SIGSTOP, "the new thread starts traced and stopped");
    ptrace(PTRACE_CONT, (pid_t)tid, 0, 0);
    ptrace(PTRACE_CONT, c, 0, 0);
    st = wait_for(c);
    check(WIFEXITED(st) && WEXITSTATUS(st) == 4, "the traced program and its thread run to the end");
}

static void attached(void)
{
    pid_t d = fork();
    if (d == 0)
        for (;;)
            spinning++;
    usleep(50000);
    check(ptrace(PTRACE_ATTACH, d, 0, 0) == 0, "PTRACE_ATTACH");
    int st = wait_for(d);
    check(WIFSTOPPED(st) && WSTOPSIG(st) == SIGSTOP, "PTRACE_ATTACH stops the process with SIGSTOP");
    check(ptrace(PTRACE_ATTACH, d, 0, 0) == -1 && errno == EPERM, "a second attach is refused");
    kill(d, SIGKILL);
    st = wait_for(d);
    check(WIFSIGNALED(st) && WTERMSIG(st) == SIGKILL, "SIGKILL ends a stopped tracee");

    pid_t k = fork();
    if (k == 0)
        for (;;)
            spinning++;
    usleep(50000);
    ptrace(PTRACE_ATTACH, k, 0, 0);
    wait_for(k);
    check(ptrace(PTRACE_KILL, k, 0, 0) == 0, "PTRACE_KILL");
    st = wait_for(k);
    check(WIFSIGNALED(st) && WTERMSIG(st) == SIGKILL, "PTRACE_KILL ends the tracee");
}

static void signals(void)
{
    for (int pass = 0; pass < 2; pass++) {
        pid_t e = fork();
        if (e == 0) {
            ptrace(PTRACE_TRACEME, 0, 0, 0);
            signal(SIGUSR1, on_usr1);
            raise(SIGUSR1);
            _exit(3);
        }
        int st = wait_for(e);
        check(WIFSTOPPED(st) && WSTOPSIG(st) == SIGUSR1, "PTRACE_TRACEME and a signal-delivery stop");
        ptrace(PTRACE_CONT, e, 0, pass ? 0 : SIGUSR1);
        st = wait_for(e);
        check(WIFEXITED(st) && WEXITSTATUS(st) == (pass ? 3 : 7), pass ? "a signal the tracer drops is not delivered" : "a signal the tracer passes on runs the handler");
    }

    pid_t g = fork();
    if (g == 0) {
        ptrace(PTRACE_TRACEME, 0, 0, 0);
        execl("/usr/bin/hello", "hello", (char *)0);
        _exit(1);
    }
    int st = wait_for(g);
    check(WIFSTOPPED(st) && WSTOPSIG(st) == SIGTRAP, "exec under PTRACE_TRACEME stops with SIGTRAP");
    ptrace(PTRACE_DETACH, g, 0, 0);
    st = wait_for(g);
    check(WIFEXITED(st) && WEXITSTATUS(st) == 0, "PTRACE_DETACH lets the program run to the end");

    pid_t x = fork();
    if (x == 0) {
        ptrace(PTRACE_TRACEME, 0, 0, 0);
        raise(SIGUSR2);
        _exit(5);
    }
    st = wait_for(x);
    ptrace(PTRACE_SETOPTIONS, x, 0, PTRACE_O_TRACEEXIT);
    ptrace(PTRACE_CONT, x, 0, 0);
    st = wait_for(x);
    unsigned long left = 0;
    ptrace(PTRACE_GETEVENTMSG, x, 0, &left);
    check(st >> 8 == (SIGTRAP | (PTRACE_EVENT_EXIT << 8)) && left == 5 << 8, "PTRACE_EVENT_EXIT stops before the exit with its status");
    ptrace(PTRACE_CONT, x, 0, 0);
    st = wait_for(x);
    check(WIFEXITED(st) && WEXITSTATUS(st) == 5, "the program exits after the exit stop");

    pid_t h = fork();
    if (h == 0) {
#if defined(__aarch64__)
        __asm__ volatile("brk #0");
#else
        __asm__ volatile("int3");
#endif
        _exit(0);
    }
    st = wait_for(h);
    check(WIFSIGNALED(st) && WTERMSIG(st) == SIGTRAP && !WCOREDUMP(st), "the illegal instruction raises SIGTRAP, and no core with RLIMIT_CORE 0");
}

#if !defined(__aarch64__)
/* x86_64: a program with its own SIGTRAP handler runs int3 once. The #BP
   frame keeps the hardware rip, the address after the INT3 byte, so the
   handler is entered once, sees that RIP in its frame, and returns to the
   instruction after the int3 (no rewind to the same int3, which would loop
   for ever); the program carries on. */
__asm__(
    ".pushsection .text\n"
    ".global trap_int3\n"
    "trap_int3:\n"
    "    int3\n"
    ".global trap_int3_next\n"
    "trap_int3_next:\n"
    "    ret\n"
    ".popsection\n");
extern char trap_int3[], trap_int3_next[];

static volatile int trap_count;
static volatile unsigned long trap_saved_rip;

static void on_trap(int sig, siginfo_t *si, void *ctx)
{
    (void)sig;
    (void)si;
    if (trap_count != 0)
        _exit(3); // a second entry: the frame went back to the same int3
    ucontext_t *uc = (ucontext_t *)ctx;
    trap_saved_rip = (unsigned long)uc->uc_mcontext.gregs[REG_RIP];
    trap_count = 1;
}

static void traphandler(void)
{
    pid_t c = fork();
    if (c == 0) {
        struct sigaction sa;
        memset(&sa, 0, sizeof sa);
        sa.sa_sigaction = on_trap;
        sa.sa_flags = SA_SIGINFO;
        sigemptyset(&sa.sa_mask);
        if (sigaction(SIGTRAP, &sa, 0) != 0)
            _exit(2);
        trap_count = 0;
        trap_saved_rip = 0;
        ((void (*)(void))(void *)trap_int3)();
        _exit(trap_count == 1 && trap_saved_rip == (unsigned long)trap_int3_next ? 0 : 1);
    }
    int st = wait_for(c);
    check(WIFEXITED(st) && WEXITSTATUS(st) == 0,
          "a SIGTRAP handler runs exactly once for int3, its saved RIP is the address after the byte, and the program carries on");
}

/* The debugger's view of the SSE state. The child leaves known values in
   XMM0 and XMM15 and a non-default MXCSR (0x9FC0), stops on a SIGSTOP it
   sends itself, and the tracer reads the FXSAVE image through GETREGSET
   NT_FPREGSET: XMM0 at byte 160, XMM15 at 400 and MXCSR at 24 (Intel SDM
   vol. 1 table 10-2). The tracer changes the three, a write with reserved
   MXCSR bits (which FXRSTOR would fault on in ring 0) is refused and
   changes nothing, and the child sees the new values after it resumes. */
struct fpimg {
    unsigned char xmm0[16];
    unsigned char xmm15[16];
    unsigned int mxcsr;
    unsigned int pad;
};
static struct fpimg fp_set, fp_out, fp_expect;

static void fp_put(struct fpimg *p, const unsigned char *a, const unsigned char *b, unsigned int mx)
{
    memcpy(p->xmm0, a, 16);
    memcpy(p->xmm15, b, 16);
    p->mxcsr = mx;
    p->pad = 0;
}

/* Put fp_set into XMM0, XMM15 and MXCSR, send this process a SIGSTOP for
   the tracer, and after the tracer continues it read the state back into
   fp_out. The registers are loaded before the stop, so the tracer's
   GETREGSET sees them in the image; the read-back after the stop proves
   the tracer's SETREGSET reached the hardware when the thread resumes. */
void fp_child_flow(struct fpimg *set, struct fpimg *out);
__asm__(
    ".text\n"
    ".globl fp_child_flow\n"
    ".type fp_child_flow, @function\n"
    "fp_child_flow:\n"
    "  pushq %rbx\n"
    "  pushq %rbp\n"
    "  movq %rdi, %rbx\n"
    "  movq %rsi, %rbp\n"
    "  movdqu 0(%rbx), %xmm0\n"
    "  movdqu 16(%rbx), %xmm15\n"
    "  ldmxcsr 32(%rbx)\n"
    // getpid, then kill(pid, SIGSTOP): syscalls 39 and 62, SIGSTOP is 19
    "  movl $39, %eax\n"
    "  syscall\n"
    "  movl %eax, %edi\n"
    "  movl $19, %esi\n"
    "  movl $62, %eax\n"
    "  syscall\n"
    "  movdqu %xmm0, 0(%rbp)\n"
    "  movdqu %xmm15, 16(%rbp)\n"
    "  stmxcsr 32(%rbp)\n"
    "  popq %rbp\n"
    "  popq %rbx\n"
    "  ret\n"
    ".size fp_child_flow, .-fp_child_flow\n");

static void fpregs(void)
{
    unsigned char a0[16], a15[16], b0[16], b15[16];
    for (int i = 0; i < 16; i++) {
        a0[i] = (unsigned char)(0x10 + i);
        a15[i] = (unsigned char)(0x80 + i);
        b0[i] = (unsigned char)(0xA0 + i);
        b15[i] = (unsigned char)(0x30 + i);
    }
    fp_put(&fp_set, a0, a15, 0x9FC0u);
    fp_put(&fp_expect, b0, b15, 0x5F80u); /* round up, all exceptions masked */
    memset(&fp_out, 0, sizeof fp_out);
    pid_t c = fork();
    if (c == 0) {
        ptrace(PTRACE_TRACEME, 0, 0, 0);
        fp_child_flow(&fp_set, &fp_out);
        int same = memcmp(fp_out.xmm0, fp_expect.xmm0, 16) == 0 && memcmp(fp_out.xmm15, fp_expect.xmm15, 16) == 0 &&
                   (fp_out.mxcsr & 0xFFC0u) == (fp_expect.mxcsr & 0xFFC0u);
        _exit(same ? 0 : 9);
    }
    int st = wait_for(c);
    check(WIFSTOPPED(st) && WSTOPSIG(st) == SIGSTOP, "the FP child stops on its own SIGSTOP");
    unsigned char fp[512];
    memset(fp, 0, sizeof fp);
    struct iovec iov = { fp, sizeof fp };
    int got = ptrace(PTRACE_GETREGSET, c, NT_FPREGSET, &iov);
    unsigned int mx = 0;
    memcpy(&mx, fp + 24, 4);
    check(got == 0 && iov.iov_len == sizeof fp && memcmp(fp + 160, fp_set.xmm0, 16) == 0 &&
              memcmp(fp + 400, fp_set.xmm15, 16) == 0 && (mx & 0xFFC0u) == (fp_set.mxcsr & 0xFFC0u),
          "NT_FPREGSET shows XMM0 at 160, XMM15 at 400 and MXCSR at 24 of the FXSAVE image");
    /* The tracer's new values. */
    memcpy(fp + 160, fp_expect.xmm0, 16);
    memcpy(fp + 400, fp_expect.xmm15, 16);
    memcpy(fp + 24, &fp_expect.mxcsr, 4);
    iov.iov_base = fp;
    iov.iov_len = sizeof fp;
    int setok = ptrace(PTRACE_SETREGSET, c, NT_FPREGSET, &iov) == 0;
    unsigned char back[512];
    struct iovec b2 = { back, sizeof back };
    int rd = ptrace(PTRACE_GETREGSET, c, NT_FPREGSET, &b2);
    unsigned int bmx = 0;
    memcpy(&bmx, back + 24, 4);
    check(setok && rd == 0 && memcmp(back + 160, fp_expect.xmm0, 16) == 0 && memcmp(back + 400, fp_expect.xmm15, 16) == 0 &&
              bmx == fp_expect.mxcsr,
          "SETREGSET NT_FPREGSET writes XMM0, XMM15 and MXCSR, read back through GETREGSET");
    /* Reserved MXCSR bits: FXRSTOR would #GP in ring 0 on them. */
    unsigned int bad = 0xFFFF1F80u;
    memcpy(fp + 24, &bad, 4);
    iov.iov_base = fp;
    iov.iov_len = sizeof fp;
    errno = 0;
    int refused = ptrace(PTRACE_SETREGSET, c, NT_FPREGSET, &iov) == -1 && errno == EIO;
    struct iovec b3 = { back, sizeof back };
    ptrace(PTRACE_GETREGSET, c, NT_FPREGSET, &b3);
    unsigned int bmx2 = 0;
    memcpy(&bmx2, back + 24, 4);
    check(refused && bmx2 == fp_expect.mxcsr, "a write with reserved MXCSR bits is refused with EIO and changes nothing");
    /* The child's copy of fp_expect: POKEDATA into its own memory (the fork
       gave it a private copy of fp_expect with the pre-change contents). */
    for (size_t off = 0; off < sizeof fp_expect; off += 8) {
        unsigned long w = 0;
        memcpy(&w, (unsigned char *)&fp_expect + off, 8);
        ptrace(PTRACE_POKEDATA, c, (void *)((unsigned long)&fp_expect + off), (void *)w);
    }
    ptrace(PTRACE_CONT, c, 0, 0);
    st = wait_for(c);
    check(WIFEXITED(st) && WEXITSTATUS(st) == 0, "the child sees the debugger's XMM0, XMM15 and MXCSR after it resumes");
}
#endif

/* Code out of a file, as a library's is: everybody who maps the file runs the
   same pages, and a breakpoint may reach only the program being debugged. */
static int traps_at(pid_t c, unsigned long at, long text)
{
    ptrace(PTRACE_CONT, c, 0, 0);
    int st = wait_for(c);
    if (!WIFSTOPPED(st) || WSTOPSIG(st) != SIGTRAP)
        return 0;
    int good = pc_of(c) == at + TRAP_LENGTH;
    ptrace(PTRACE_POKETEXT, c, (void *)at, text);
#if !defined(__aarch64__)
    struct user_regs_struct regs;
    if (!regs_of(c, &regs))
        return 0;
    regs.rip = at;
    struct iovec iov = { &regs, sizeof regs };
    good = good && ptrace(PTRACE_SETREGSET, c, NT_PRSTATUS, &iov) == 0;
#endif
    return good;
}

static long trap_in(long text)
{
#if defined(__aarch64__)
    return (text & ~0xffffffffL) | 0xd4200000L;
#else
    return (text & ~0xffL) | 0xCC;
#endif
}

static int __attribute__((noinline, aligned(4096))) gives_42(void)
{
    return 42;
}

static int __attribute__((noinline, aligned(4096))) gives_43(void)
{
    return 43;
}

/* Where these two functions are in this program's own file, the one file a
   program may map as code besides the system's libraries. */
static long in_file(int fd, long size)
{
    const char *one = (const char *)gives_42, *two = (const char *)gives_43;
    const char *file = mmap(0, size, PROT_READ, MAP_PRIVATE, fd, 0);
    long apart = two - one, found = -1;
    if (file == MAP_FAILED)
        return -1;
    for (long at = 0; at + 16 <= size && found < 0; at++)
        if (at + apart >= 0 && at + apart + 16 <= size && file[at] == *one && memcmp(file + at, one, 16) == 0 && memcmp(file + at + apart, two, 16) == 0)
            found = at;
    munmap((void *)file, size);
    return found;
}

static void shared_code(void)
{
    char path[512] = "";
    int fd = readlink("/proc/self/exe", path, sizeof path - 1) > 0 ? open(path, O_RDONLY) : -1;
    long first = fd < 0 ? -1 : in_file(fd, lseek(fd, 0, SEEK_END));
    long second = first + ((const char *)gives_43 - (const char *)gives_42);
    check(first >= 0, "the program finds its code in its own file");
    if (first < 0)
        return;
    char *one = mmap(0, 8192, PROT_READ | PROT_EXEC, MAP_PRIVATE, fd, first & ~4095L);
    char *two = mmap(0, 8192, PROT_READ | PROT_EXEC, MAP_PRIVATE, fd, second & ~4095L);
    long *both = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    check(one != MAP_FAILED && two != MAP_FAILED && both != MAP_FAILED, "a file's code and a page of memory are mapped");
    if (one == MAP_FAILED || two == MAP_FAILED || both == MAP_FAILED)
        return;
    int (*ran)(void) = (int (*)(void))(one + (first & 4095)), (*fresh)(void) = (int (*)(void))(two + (second & 4095));
    *both = 1;
    int once = ran();
    pid_t c = fork();
    if (c == 0) {
        ptrace(PTRACE_TRACEME, 0, 0, 0);
        raise(SIGSTOP);
        _exit(ran() == 42 && fresh() == 43 && *both == 2 ? 0 : 1);
    }
    wait_for(c);
    long text = ptrace(PTRACE_PEEKTEXT, c, ran, 0), text2 = ptrace(PTRACE_PEEKTEXT, c, fresh, 0), seen = 0;
    check(ptrace(PTRACE_POKETEXT, c, ran, trap_in(text)) == 0 && ptrace(PTRACE_PEEKTEXT, c, ran, 0) == trap_in(text), "a breakpoint goes into a library function that has run");
    check(ptrace(PTRACE_POKETEXT, c, fresh, trap_in(text2)) == 0 && ptrace(PTRACE_PEEKTEXT, c, fresh, 0) == trap_in(text2), "a breakpoint goes into a library function that has not run");
    check(once == 42 && ran() == 42 && fresh() == 43, "the same code in another program has no breakpoint");
    check(pread(fd, &seen, sizeof seen, second) == sizeof seen && seen == text2, "the file has no breakpoint");
    check(ptrace(PTRACE_POKEDATA, c, both, 2L) == 0 && *both == 1, "a write into memory a fork shares stays in one program");
    long *clock = (long *)getauxval(AT_SYSINFO_EHDR);
    if (clock) {
        long was = *clock;
        ptrace(PTRACE_POKEDATA, c, clock, ~was);
        check(*(volatile long *)clock == was, "a write into the kernel's clock page stays out of other programs");
    }
    check(traps_at(c, (unsigned long)ran, text), "the breakpoint in the function that had run is hit");
    check(traps_at(c, (unsigned long)fresh, text2), "the breakpoint in the function that had not run is hit");
    ptrace(PTRACE_CONT, c, 0, 0);
    int st = wait_for(c);
    check(WIFEXITED(st) && WEXITSTATUS(st) == 0, "the program then runs to the end");
    munmap(one, 8192);
    munmap(two, 8192);
    munmap(both, 4096);
    close(fd);
}

int main(void)
{
    struct rlimit core;
    check(getrlimit(RLIMIT_CORE, &core) == 0 && core.rlim_cur == 0, "RLIMIT_CORE starts at 0");
    check(prctl(PR_GET_DUMPABLE) == 1, "PR_GET_DUMPABLE");
    check(ptrace(PTRACE_SEIZE, getpid(), 0, 0) == -1 && errno == EPERM, "a process cannot trace itself");
    seized();
    cloned();
    attached();
    signals();
    shared_code();
#if !defined(__aarch64__)
    traphandler();
    fpregs();
#endif
    printf("ptrace checks: %d failed\n", failed);
    return failed != 0;
}
