/*
 * cacross: what a debugger does to a program in another process group beyond the requests
 * cattach checks one by one. Threads on both sides, single steps under a SIGCHLD handler,
 * following a fork, and what a program with fewer permissions may not do.
 *
 *   cacross            every check, against targets it starts itself: the kernel keeps those in
 *                      the group of the command that started them
 *   cacross --serve F  start three targets and leave them running, F1 to F3: they are in groups
 *                      of their own once the command has ended
 *   cacross --trace F  every check against those
 *   cacross --jail F   as a program without `shell`: every way in has to be refused
 */
#define _GNU_SOURCE
#include <errno.h>
#include <pthread.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ptrace.h>
#include <sys/syscall.h>
#include <sys/uio.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define MAGIC 0x11223344556677UL
#define SLED 32

struct sheet {
    int pid, tid;
    unsigned long magic, flag, sled;
};

static int fails;
static volatile unsigned long magic = MAGIC;
static volatile unsigned long flag;
static volatile int second;

static void check(const char *what, int good) {
    int e = errno;
    if (good)
        printf("ok   %s\n", what);
    else {
        printf("FAIL %s (errno %d)\n", what, e);
        fails++;
    }
    fflush(stdout);
}

static void nap(int ms) {
    struct timespec t = {ms / 1000, (long)(ms % 1000) * 1000000};
    while (nanosleep(&t, &t) < 0 && errno == EINTR) {
    }
}

/* ---- the target ---- */

extern char sled[];
__asm__(".text\n.globl sled\nsled:\n.rept 32\nnop\n.endr\njmp sled\n");

static void *worker(void *arg) {
    (void)arg;
    second = (int)syscall(SYS_gettid);
    while (flag != 1)
        nap(20);
    return NULL;
}

static int target(const char *path) {
    pthread_t t;
    if (pthread_create(&t, NULL, worker, NULL))
        return 2;
    while (!second)
        nap(5);
    char tmp[128];
    snprintf(tmp, sizeof tmp, "%s.new", path);
    FILE *f = fopen(tmp, "w");
    if (!f)
        return 2;
    fprintf(f, "%d %d %lx %lx %lx\n", (int)getpid(), second, (unsigned long)&magic, (unsigned long)&flag, (unsigned long)sled);
    fclose(f);
    rename(tmp, path);
    for (int i = 0; i < 6000; i++) {
        if (flag == 2) {
            flag = 0;
            int pid = fork();
            if (pid == 0)
                _exit(41);
            int st = 0;
            int got = waitpid(pid, &st, 0);
            flag = got == pid && WIFEXITED(st) && WEXITSTATUS(st) == 41 ? 3 : 4;
        }
        if (flag == 5)
            ((void (*)(void))sled)();
        if (flag == 6)
            return 7;
        while (flag == 7) {
            syscall(SYS_getpid);
            syscall(SYS_getuid);
        }
        while (flag == 8) {
            struct timespec t = {0, 20000};
            nanosleep(&t, NULL);
        }
        nap(10);
    }
    return 3;
}

static const char *self_name = "cacross.app";
static int read_sheet(const char *path, struct sheet *s);

static int start(const char *path, struct sheet *s) {
    unlink(path);
    int pid = fork();
    if (pid == 0) {
        if (fork())
            _exit(0);
        setsid();
        execlp(self_name, "cacross", "--target", path, (char *)NULL);
        _exit(127);
    }
    waitpid(pid, NULL, 0);
    for (int i = 0; i < 200; i++) {
        if (read_sheet(path, s))
            return 1;
        nap(50);
    }
    return 0;
}

/* ---- the tracer ---- */

static int wait_for(int pid, int *status) {
    for (int i = 0; i < 400; i++) {
        int r = waitpid(pid, status, __WALL | WNOHANG);
        if (r == pid)
            return 1;
        if (r < 0 && errno != EINTR)
            return 0;
        nap(10);
    }
    errno = ETIMEDOUT;
    return 0;
}

static int set_flag(const struct sheet *s, int pid, unsigned long v) {
    return ptrace(PTRACE_POKEDATA, pid, (void *)s->flag, (void *)v) == 0;
}

static unsigned long get(int pid, unsigned long at) {
    errno = 0;
    return (unsigned long)ptrace(PTRACE_PEEKDATA, pid, (void *)at, NULL);
}

/* Run by a thread that is not the first of its process: the tracer is the process. */
static void *threads_body(void *arg) {
    struct sheet *s = arg;
    int st = 0;
    check("a thread attaches to a program elsewhere", ptrace(PTRACE_ATTACH, s->pid, NULL, NULL) == 0);
    check("and is told of the stop", wait_for(s->pid, &st) && WIFSTOPPED(st) && WSTOPSIG(st) == SIGSTOP);
    errno = 0;
    check("a second attach is refused", ptrace(PTRACE_ATTACH, s->pid, NULL, NULL) < 0 && errno == EPERM);
    check("it attaches to the program's second thread", ptrace(PTRACE_ATTACH, s->tid, NULL, NULL) == 0);
    check("and is told of that stop", wait_for(s->tid, &st) && WIFSTOPPED(st) && WSTOPSIG(st) == SIGSTOP);
    check("both show the same memory", get(s->pid, s->magic) == MAGIC && get(s->tid, s->magic) == MAGIC);
    check("the second thread is told to end", set_flag(s, s->pid, 1) && ptrace(PTRACE_CONT, s->tid, NULL, NULL) == 0);
    errno = 0;
    check("a running thread answers ESRCH", ptrace(PTRACE_PEEKDATA, s->tid, (void *)s->magic, NULL) < 0 && errno == ESRCH);
    check("its end is reported", wait_for(s->tid, &st) && WIFEXITED(st));
    errno = 0;
    check("and then there is nothing more to wait for", waitpid(s->tid, &st, __WALL | WNOHANG) < 0 && errno == ECHILD);
    check("the program is let go", ptrace(PTRACE_DETACH, s->pid, NULL, NULL) == 0);
    return NULL;
}

static void on_child(int sig) {
    (void)sig;
}

static void steps(const struct sheet *s, int restart) {
    struct sigaction sa;
    memset(&sa, 0, sizeof sa);
    sa.sa_handler = on_child;
    sa.sa_flags = restart ? SA_RESTART : 0;
    sigaction(SIGCHLD, &sa, NULL);
    int st = 0, wrong = 0, eintr = 0, n = 0;
    unsigned long was = ptrace(PTRACE_PEEKUSER, s->pid, (void *)(16L * 8), NULL);
    for (; n < 400; n++) {
        while (ptrace(PTRACE_SINGLESTEP, s->pid, NULL, NULL) < 0) {
            if (errno != EINTR) {
                wrong = -errno;
                break;
            }
            eintr++;
        }
        int r;
        while ((r = waitpid(s->pid, &st, __WALL)) < 0 && errno == EINTR) {
        }
        if (wrong < 0 || r != s->pid || !WIFSTOPPED(st) || WSTOPSIG(st) != SIGTRAP)
            break;
        unsigned long now = ptrace(PTRACE_PEEKUSER, s->pid, (void *)(16L * 8), NULL);
        if (now != (was == s->sled + SLED ? s->sled : was + 1))
            wrong++;
        was = now;
    }
    printf("     %d steps, %d wrong, %d calls ended by a signal, last status %x\n", n, wrong, eintr, st);
    check(restart ? "a step is one instruction under a SIGCHLD handler" : "and under one that does not restart calls", n == 400 && wrong == 0);
    signal(SIGCHLD, SIG_DFL);
}

static void stepping(const struct sheet *s) {
    int st = 0;
    check("seize and interrupt", ptrace(PTRACE_SEIZE, s->pid, NULL, NULL) == 0 && ptrace(PTRACE_INTERRUPT, s->pid, NULL, NULL) == 0 && wait_for(s->pid, &st));
    check("the target goes to its sled", set_flag(s, s->pid, 5) && ptrace(PTRACE_CONT, s->pid, NULL, NULL) == 0);
    nap(200);
    unsigned long at = 0;
    if (ptrace(PTRACE_INTERRUPT, s->pid, NULL, NULL) == 0 && wait_for(s->pid, &st))
        at = ptrace(PTRACE_PEEKUSER, s->pid, (void *)(16L * 8), NULL);
    check("and is found there", at >= s->sled && at <= s->sled + SLED);
    steps(s, 1);
    steps(s, 0);
}

static double now_ms(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return (double)t.tv_sec * 1e3 + (double)t.tv_nsec / 1e6;
}

/* What strace does, call after call. A stop that nobody is woken for shows as a wait of as long
 * as the kernel's next look around takes, a tenth of a second. */
static void syscalls(const struct sheet *s) {
    int st = 0, slow = 0, n = 0;
    double worst = 0, all = now_ms();
    check("seize to watch calls", ptrace(PTRACE_SEIZE, s->pid, NULL, (void *)(long)PTRACE_O_TRACESYSGOOD) == 0 && ptrace(PTRACE_INTERRUPT, s->pid, NULL, NULL) == 0 && wait_for(s->pid, &st));
    set_flag(s, s->pid, 7);
    for (; n < 400; n++) {
        double t = now_ms();
        if (ptrace(PTRACE_SYSCALL, s->pid, NULL, NULL) < 0)
            break;
        int r;
        while ((r = waitpid(-1, &st, __WALL)) > 0 && r != s->pid) {
        }
        if (r < 0 || !WIFSTOPPED(st))
            break;
        t = now_ms() - t;
        if (n > 4 && t > 50)
            slow++;
        if (n > 4 && t > worst)
            worst = t;
    }
    printf("     %d stops in %.1f ms, the slowest %.2f ms\n", n, now_ms() - all, worst);
    check("every stop arrives at once", n == 400 && slow == 0);
    set_flag(s, s->pid, 0);
    check("the target is let go", ptrace(PTRACE_DETACH, s->pid, NULL, NULL) == 0);
}

/* A target that keeps going to sleep is often on its way back from a core, with a call nobody has
 * looked at, when the interrupt comes. A stop that is reported has to last. */
static void interrupts(const struct sheet *s) {
    int st = 0, n = 0;
    check("seize to interrupt a busy program", ptrace(PTRACE_SEIZE, s->pid, NULL, NULL) == 0 && ptrace(PTRACE_INTERRUPT, s->pid, NULL, NULL) == 0 && wait_for(s->pid, &st));
    set_flag(s, s->pid, 8);
    for (; n < 2000; n++) {
        if (ptrace(PTRACE_CONT, s->pid, NULL, NULL) < 0)
            break;
        /* Let it get a little way, another distance each time. */
        for (volatile int k = n % 97 * 40; k > 0; k--) {
        }
        if (ptrace(PTRACE_INTERRUPT, s->pid, NULL, NULL) < 0)
            break;
        if (waitpid(s->pid, &st, __WALL) != s->pid || !WIFSTOPPED(st) || get(s->pid, s->magic) != MAGIC)
            break;
    }
    printf("     %d interrupts\n", n);
    check("it stays stopped after each", n == 2000);
    if (n < 2000 && ptrace(PTRACE_INTERRUPT, s->pid, NULL, NULL) == 0)
        wait_for(s->pid, &st);
    set_flag(s, s->pid, 0);
    check("and is let go", ptrace(PTRACE_DETACH, s->pid, NULL, NULL) == 0);
}

/* A parent that waits hears of its child at once, with SIGCHLD left alone, caught or ignored. */
static void waiting(const char *what, void (*how)(int)) {
    signal(SIGCHLD, how);
    double all = 0, worst = 0;
    int n = 0;
    for (; n < 30; n++) {
        int p[2];
        if (pipe(p))
            break;
        int pid = fork();
        if (pid == 0) {
            nap(20);
            double t = now_ms();
            (void)!write(p[1], &t, sizeof t);
            _exit(0);
        }
        int r;
        while ((r = waitpid(pid, NULL, 0)) < 0 && errno == EINTR) {
        }
        double t = now_ms(), ended = 0;
        int good = read(p[0], &ended, sizeof ended) == sizeof ended && (how == SIG_IGN ? r < 0 && errno == ECHILD : r == pid);
        close(p[0]);
        close(p[1]);
        if (!good)
            break;
        all += t - ended;
        if (t - ended > worst)
            worst = t - ended;
    }
    printf("     SIGCHLD %s: %d waits, %.2f ms after the end, the slowest %.2f ms\n", what, n, all / (n ? n : 1), worst);
    check("a wait ends with the child", n == 30 && worst < 30);
    signal(SIGCHLD, SIG_DFL);
}

static void following(const struct sheet *s) {
    int st = 0;
    long opts = PTRACE_O_TRACEFORK | PTRACE_O_TRACESYSGOOD;
    check("seize to follow forks", ptrace(PTRACE_SEIZE, s->pid, NULL, (void *)opts) == 0 && ptrace(PTRACE_INTERRUPT, s->pid, NULL, NULL) == 0 && wait_for(s->pid, &st));
    set_flag(s, s->pid, 2);
    ptrace(PTRACE_CONT, s->pid, NULL, NULL);
    check("the fork is reported", wait_for(s->pid, &st) && st >> 8 == (SIGTRAP | PTRACE_EVENT_FORK << 8));
    unsigned long child = 0;
    ptrace(PTRACE_GETEVENTMSG, s->pid, NULL, &child);
    check("the child stops for the tracer", child > 0 && wait_for((int)child, &st) && WIFSTOPPED(st));
    ptrace(PTRACE_CONT, (int)child, NULL, NULL);
    ptrace(PTRACE_CONT, s->pid, NULL, NULL);
    check("the tracer hears how the child ended", wait_for((int)child, &st) && WIFEXITED(st) && WEXITSTATUS(st) == 41);
    nap(300);
    /* The fork's SIGCHLD stops the parent too; let it through. */
    for (int i = 0; i < 20 && waitpid(s->pid, &st, __WALL | WNOHANG) == s->pid; i++) {
        ptrace(PTRACE_CONT, s->pid, NULL, (void *)(long)(st >> 16 ? 0 : WSTOPSIG(st)));
        nap(50);
    }
    nap(300);
    ptrace(PTRACE_INTERRUPT, s->pid, NULL, NULL);
    wait_for(s->pid, &st);
    check("and the parent still got its own answer", get(s->pid, s->flag) == 3);
    check("the target is told to finish", set_flag(s, s->pid, 6) && ptrace(PTRACE_CONT, s->pid, NULL, NULL) == 0);
    check("its exit code reaches the tracer", wait_for(s->pid, &st) && WIFEXITED(st) && WEXITSTATUS(st) == 7);
}

static long vm(int nr, int pid, void *here, unsigned long there, unsigned long n) {
    struct iovec a = {here, n}, b = {(void *)there, n};
    return syscall(nr, (long)pid, &a, 1L, &b, 1L, 0L);
}

static void memory(const struct sheet *s) {
    unsigned long v = 0;
    static char big[10000];
    check("process_vm_readv without attaching", vm(SYS_process_vm_readv, s->pid, &v, s->magic, 8) == 8 && v == MAGIC);
    errno = 0;
    check("an address that is not there is EFAULT", vm(SYS_process_vm_readv, s->pid, &v, 0x1000, 8) < 0 && errno == EFAULT);
    check("nothing to read is 0", vm(SYS_process_vm_readv, s->pid, &v, s->magic, 0) == 0);
    v = 77;
    check("process_vm_writev", vm(SYS_process_vm_writev, s->pid, &v, s->flag, 8) == 8 && vm(SYS_process_vm_readv, s->pid, &v, s->flag, 8) == 8 && v == 77);
    errno = 0;
    long n = vm(SYS_process_vm_writev, s->pid, big, s->sled, sizeof big);
    check("a long write into code is refused, not taken", n < 0 && errno == EFAULT);
    errno = 0;
    check("no such process is ESRCH", vm(SYS_process_vm_readv, 999999, &v, s->magic, 8) < 0 && errno == ESRCH);
    errno = 0;
    check("launchd is not an ordinary program's to trace", getuid() == 0 || (ptrace(PTRACE_SEIZE, 1, NULL, NULL) < 0 && errno == EPERM));
}

static int refused(const char *what, long r) {
    int good = r < 0 && errno == EPERM;
    check(what, good);
    errno = 0;
    return good;
}

static int read_sheet(const char *path, struct sheet *s) {
    FILE *f = fopen(path, "r");
    if (!f)
        return 0;
    int n = fscanf(f, "%d %d %lx %lx %lx", &s->pid, &s->tid, &s->magic, &s->flag, &s->sled);
    fclose(f);
    return n == 5;
}

static int jail(const char *path) {
    struct sheet s = {0};
    if (!read_sheet(path, &s)) {
        check("a target is there", 0);
        return 1;
    }
    unsigned long v = 0;
    refused("attach is refused", ptrace(PTRACE_ATTACH, s.pid, NULL, NULL));
    refused("seize is refused", ptrace(PTRACE_SEIZE, s.pid, NULL, (void *)(long)PTRACE_O_EXITKILL));
    refused("attach to a thread is refused", ptrace(PTRACE_ATTACH, s.tid, NULL, NULL));
    refused("reading its memory is refused", vm(SYS_process_vm_readv, s.pid, &v, s.magic, 8));
    v = 6;
    refused("writing it is refused", vm(SYS_process_vm_writev, s.pid, &v, s.flag, 8));
    errno = 0;
    check("and there is nothing to wait for", waitpid(s.pid, NULL, __WALL | WNOHANG) < 0 && errno == ECHILD);
    nap(300);
    check("the target is still there", kill(s.pid, 0) == 0);
    kill(s.pid, SIGKILL);
    return fails;
}

int main(int argc, char **argv) {
    if (argc > 0 && argv[0][0])
        self_name = argv[0];
    if (argc == 3 && !strcmp(argv[1], "--target"))
        return target(argv[2]);
    if (argc == 3 && !strcmp(argv[1], "--serve")) {
        for (int i = 1; i <= 3; i++) {
            struct sheet s;
            char path[128];
            snprintf(path, sizeof path, "%s%d", argv[2], i);
            check("a target runs", start(path, &s));
        }
        return fails;
    }
    if (argc == 3 && !strcmp(argv[1], "--jail")) {
        jail(argv[2]);
        printf("across checks: %d failed\n", fails);
        return fails != 0;
    }
    struct sheet s[3] = {0};
    int serving = argc == 3 && !strcmp(argv[1], "--trace");
    for (int i = 0; i < 3; i++) {
        char path[128];
        snprintf(path, sizeof path, "%s%d", serving ? argv[2] : "/tmp/across", i + 1);
        if (!(serving ? read_sheet(path, &s[i]) : start(path, &s[i]))) {
            check("a target is there", 0);
            return 1;
        }
    }
    struct sheet a = s[0], b = s[1], c = s[2];
    memory(&a);
    {
        pthread_t t;
        pthread_create(&t, NULL, threads_body, &a);
        pthread_join(t, NULL);
        kill(a.pid, SIGKILL);
        stepping(&b);
        ptrace(PTRACE_KILL, b.pid, NULL, NULL);
        int st = 0;
        check("PTRACE_KILL ends it and is reported", wait_for(b.pid, &st) && WIFSIGNALED(st) && WTERMSIG(st) == SIGKILL);
        syscalls(&c);
        interrupts(&c);
        following(&c);
        waiting("by default", SIG_DFL);
        waiting("caught", on_child);
        waiting("ignored", SIG_IGN);
    }
    printf("across checks: %d failed\n", fails);
    return fails != 0;
}
