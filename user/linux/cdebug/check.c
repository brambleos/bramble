#define _GNU_SOURCE
#include <elf.h>
#include <errno.h>
#include <pthread.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/prctl.h>
#include <sys/ptrace.h>
#include <sys/resource.h>
#include <sys/syscall.h>
#include <sys/uio.h>
#include <sys/user.h>
#include <sys/wait.h>
#include <unistd.h>

static volatile int go;
static volatile long marker = 0x1234;
static volatile long spinning;
static int failed;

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
    while (!go)
        ;
    probe();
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
#else
    check(WIFSTOPPED(st) && WSTOPSIG(st) == SIGTRAP && code_of(c) == TRAP_BRKPT && pc_of(c) == (unsigned long)probe, "the planted int3 stops with SIGTRAP at the function");
#endif
    ptrace(PTRACE_POKETEXT, c, (void *)probe, text);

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
    printf("ptrace checks: %d failed\n", failed);
    return failed != 0;
}
