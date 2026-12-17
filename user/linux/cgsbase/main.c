// cgsbase: the task's own GS base across the kernel's ring-3 entries and
// exits. A program may write its GS base (CR4.FSGSBASE), to any value at
// all; the kernel must never read it, trust it, or let it confuse an
// entry, a fault, a signal or a preemption. Runs on all four cores, and
// the leader thread also checks that alarm()/SIGALRM fire.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <sched.h>
#include <setjmp.h>
#include <signal.h>
#include <stdarg.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <sys/time.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define CORES 4
#define WILD 0xDEAD0000BEEF0000ull
#define ROUNDS 10

static int failures;
static pthread_mutex_t say_lock = PTHREAD_MUTEX_INITIALIZER;

static void say(const char *fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    pthread_mutex_lock(&say_lock);
    vprintf(fmt, ap);
    printf("\n");
    fflush(stdout);
    pthread_mutex_unlock(&say_lock);
    va_end(ap);
}

static void bad(const char *fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    pthread_mutex_lock(&say_lock);
    __atomic_add_fetch(&failures, 1, __ATOMIC_RELAXED);
    printf("BAD ");
    vprintf(fmt, ap);
    printf("\n");
    fflush(stdout);
    pthread_mutex_unlock(&say_lock);
    va_end(ap);
}

static inline uint64_t rdgsbase_user(void) {
    uint64_t v;
    __asm__ volatile("rdgsbase %0" : "=r"(v));
    return v;
}

static inline void wrgsbase_user(uint64_t v) {
    __asm__ volatile("wrgsbase %0" ::"r"(v) : "memory");
}

static int has_fsgsbase(void) {
    unsigned a, b, c, d;
    __asm__ volatile("cpuid" : "=a"(a), "=b"(b), "=c"(c), "=d"(d) : "a"(7), "c"(0));
    return (b & 1) != 0;
}

static uint64_t wild_for(int slot) {
    // A wild base: neither mapped nor canonical-looking, distinct per
    // thread so a switch that carried the wrong base would be seen at once.
    return WILD | ((uint64_t)(slot + 1) << 8);
}

static __thread struct {
    int slot;
    uint64_t wild;
    sigjmp_buf fault_jmp;
    volatile sig_atomic_t faulted;
    volatile sig_atomic_t got_usr;
    volatile sig_atomic_t got_alrm;
    volatile sig_atomic_t handler_bad;
    char alt[65536];
} tls;

static void on_segv(int sig, siginfo_t *si, void *ctx) {
    (void)sig; (void)si; (void)ctx;
    tls.faulted++;
    siglongjmp(tls.fault_jmp, 1);
}

static void on_usr(int sig) {
    (void)sig;
    tls.got_usr++;
}

static void on_alrm(int sig) {
    (void)sig;
    tls.got_alrm++;
    // A signal handler runs with the task's own GS base live: the one the
    // program gave this thread. Record a mismatch for the thread to
    // report; no stdio or lock inside a handler.
    if (rdgsbase_user() != tls.wild) tls.handler_bad = 1;
}

static void install_handlers(void) {
    stack_t ss = {.ss_sp = tls.alt, .ss_size = sizeof tls.alt, .ss_flags = 0};
    sigaltstack(&ss, NULL);
    struct sigaction sa;
    memset(&sa, 0, sizeof sa);
    sa.sa_sigaction = on_segv;
    sa.sa_flags = SA_SIGINFO | SA_ONSTACK | SA_NODEFER;
    sigaction(SIGSEGV, &sa, NULL);
    sigaction(SIGBUS, &sa, NULL);
    memset(&sa, 0, sizeof sa);
    sa.sa_handler = on_usr;
    sa.sa_flags = SA_RESTART | SA_ONSTACK;
    sigaction(SIGUSR1, &sa, NULL);
    memset(&sa, 0, sizeof sa);
    sa.sa_handler = on_alrm;
    sa.sa_flags = SA_RESTART | SA_ONSTACK;
    sigaction(SIGALRM, &sa, NULL);
}

static void check(const char *what) {
    uint64_t now = rdgsbase_user();
    if (now != tls.wild) bad("thread %d: after %s gs base is %#llx, expected %#llx",
                             tls.slot, what, (unsigned long long)now, (unsigned long long)tls.wild);
}

static void syscall_step(void) {
    long pid = syscall(SYS_getpid);
    if (pid <= 0) bad("thread %d: getpid gave %ld errno %d", tls.slot, pid, errno);
    struct timespec ts = {0, 1000000};
    if (nanosleep(&ts, NULL) != 0) bad("thread %d: nanosleep gave errno %d", tls.slot, errno);
    int fd = open("/dev/null", O_WRONLY);
    if (fd >= 0) { ssize_t n = write(fd, "x", 1); close(fd); if (n != 1) bad("thread %d: write /dev/null gave %zd", tls.slot, n); }
    check("syscall");
}

static void fault_step(void) {
    // A fault the task takes and survives: read from address 0x1000 (no
    // page there) and from a PROT_NONE page of the task's own. The kernel
    // faults, delivers SIGSEGV through the trap path, the handler longjmps
    // back, and the task resumes with its own GS base.
    tls.faulted = 0;
    if (sigsetjmp(tls.fault_jmp, 1) == 0) {
        volatile uint64_t *p = (volatile uint64_t *)(uintptr_t)0x1000;
        uint64_t v = *p;
        (void)v;
        bad("thread %d: read of 0x1000 did not fault", tls.slot);
    } else if (!tls.faulted) {
        bad("thread %d: fault returned without the handler", tls.slot);
    }
    void *np = mmap(NULL, 4096, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (np == MAP_FAILED) {
        bad("thread %d: mmap PROT_NONE gave errno %d", tls.slot, errno);
    } else if (sigsetjmp(tls.fault_jmp, 1) == 0) {
        volatile uint64_t *p = (volatile uint64_t *)np;
        uint64_t v = *p;
        (void)v;
        bad("thread %d: read of PROT_NONE did not fault", tls.slot);
    } else if (!tls.faulted) {
        bad("thread %d: fault on PROT_NONE returned without handler", tls.slot);
    }
    check("fault");
}

static void signal_step(void) {
    tls.got_usr = 0;
    raise(SIGUSR1);
    if (!tls.got_usr) bad("thread %d: SIGUSR1 handler did not run", tls.slot);
    if (tls.handler_bad) { bad("thread %d: handler saw the wrong gs base", tls.slot); tls.handler_bad = 0; }
    check("signal");
}

static void preempt_step(void) {
    struct timespec ts = {0, 2000000};
    for (int i = 0; i < 20; i++) nanosleep(&ts, NULL);
    sched_yield();
    check("preempt");
}

static void *worker(void *arg) {
    int slot = (int)(intptr_t)arg;
    cpu_set_t set;
    CPU_ZERO(&set);
    CPU_SET(slot, &set);
    if (sched_setaffinity(0, sizeof set, &set) != 0) bad("thread %d: sched_setaffinity gave errno %d", slot, errno);
    tls.slot = slot;
    tls.wild = wild_for(slot + 1);
    install_handlers();
    // SIGALRM is process-wide and is taken up by the leader; the workers
    // block it so it lands there.
    sigset_t mask;
    sigemptyset(&mask);
    sigaddset(&mask, SIGALRM);
    pthread_sigmask(SIG_BLOCK, &mask, NULL);
    wrgsbase_user(tls.wild);
    if (rdgsbase_user() != tls.wild) bad("thread %d: wrgsbase did not stick (read %#llx)", slot, (unsigned long long)rdgsbase_user());
    say("thread %d: running on cpu %d with gs base %#llx", slot, sched_getcpu(), (unsigned long long)rdgsbase_user());
    for (int r = 0; r < ROUNDS; r++) {
        syscall_step();
        fault_step();
        signal_step();
        preempt_step();
    }
    check("all");
    return NULL;
}

// The leader: its own wild GS base, then alarm()/SIGALRM (the process-wide
// ITIMER_REAL reaches the leader because the workers block SIGALRM).
static void alarm_checks(void) {
    tls.slot = -1;
    tls.wild = wild_for(0);
    wrgsbase_user(tls.wild);
    unsigned left = alarm(1);
    if (left != 0) bad("alarm(1) answered %u, expected 0", left);
    struct itimerval it;
    if (getitimer(ITIMER_REAL, &it) != 0) bad("getitimer gave errno %d", errno);
    else if (it.it_value.tv_sec != 1 && it.it_value.tv_usec < 900000)
        bad("getitimer after alarm(1) reads %ld.%06ld", (long)it.it_value.tv_sec, (long)it.it_value.tv_usec);
    left = alarm(0);
    if (left == 0) bad("alarm(0) answered 0, the timer was not armed");
    tls.got_alrm = 0;
    it.it_interval.tv_sec = 0;
    it.it_interval.tv_usec = 0;
    it.it_value.tv_sec = 0;
    it.it_value.tv_usec = 150000;
    if (setitimer(ITIMER_REAL, &it, NULL) != 0) bad("setitimer gave errno %d", errno);
    for (int i = 0; i < 60 && !tls.got_alrm; i++) {
        struct timespec ts = {0, 50000000};
        nanosleep(&ts, NULL);
    }
    if (!tls.got_alrm) bad("SIGALRM did not fire from setitimer(150ms)");
    if (tls.handler_bad) { bad("alarm handler saw the wrong gs base"); tls.handler_bad = 0; }
    tls.got_alrm = 0;
    left = alarm(1);
    if (left != 0) bad("second alarm(1) answered %u", left);
    for (int i = 0; i < 100 && !tls.got_alrm; i++) {
        struct timespec ts = {0, 50000000};
        nanosleep(&ts, NULL);
    }
    if (!tls.got_alrm) bad("SIGALRM did not fire from alarm(1)");
    if (tls.handler_bad) { bad("alarm handler saw the wrong gs base"); tls.handler_bad = 0; }
    check("alarm");
    say("leader: alarm()/SIGALRM fired, gs base %#llx kept", (unsigned long long)rdgsbase_user());
}

// Addresses and flags a program can hand the kernel for its own return to
// ring 3. None may do more than end the program that chose them: a return to
// an address in the non-canonical hole faults in the kernel, not in the program,
// unless the kernel looks first; so does an IRET with NT set.
static void wild_handler(const char *what, uint64_t at, int both) {
    pid_t pid = fork();
    if (pid < 0) { bad("%s: fork gave errno %d", what, errno); return; }
    if (pid == 0) {
        struct sigaction sa;
        memset(&sa, 0, sizeof sa);
        sa.sa_handler = (void (*)(int))at;
        sigaction(SIGUSR1, &sa, NULL);
        sa.sa_handler = both ? (void (*)(int))at : SIG_DFL;
        sigaction(SIGSEGV, &sa, NULL);
        raise(SIGUSR1);
        _exit(9);
    }
    int st = 0;
    waitpid(pid, &st, 0);
    if (!WIFSIGNALED(st) || WTERMSIG(st) != SIGSEGV) bad("%s: status %#x, expected death by SIGSEGV", what, st);
    else say("%s: ended that program only", what);
}

static void nested_flag(void) {
    pid_t pid = fork();
    if (pid < 0) { bad("NT: fork gave errno %d", errno); return; }
    if (pid == 0) {
        __asm__ volatile("pushfq\n orq $0x4000, (%%rsp)\n popfq" ::: "memory", "cc");
        struct timespec a, b;
        clock_gettime(CLOCK_MONOTONIC, &a);
        do {
            syscall(SYS_getppid);
            clock_gettime(CLOCK_MONOTONIC, &b);
        } while ((b.tv_sec - a.tv_sec) * 1000000000L + b.tv_nsec - a.tv_nsec < 50000000L);
        _exit(0);
    }
    int st = 0;
    waitpid(pid, &st, 0);
    if (!WIFEXITED(st) || WEXITSTATUS(st) != 0) bad("the NT flag: status %#x, expected a plain exit", st);
    else say("the NT flag: the program ran on and ended by itself");
}

int main(void) {
    wild_handler("a handler just past the user half", 0x0000800000000000ull, 0);
    wild_handler("a handler far in the hole", 0xDEAD000000000000ull, 0);
    wild_handler("a handler in the kernel half", 0xFFFF800000000000ull, 0);
    wild_handler("the same handler for SIGSEGV", 0x0000800000000000ull, 1);
    nested_flag();
    long cores = sysconf(_SC_NPROCESSORS_ONLN);
    say("cgsbase: %ld cpus, fsgsbase %d", cores, has_fsgsbase());
    if (!has_fsgsbase()) { say("cgsbase: no FSGSBASE, nothing to test"); return 0; }
    install_handlers();
    pthread_t th[CORES];
    for (int c = 0; c < CORES; c++) {
        int rc = pthread_create(&th[c], NULL, worker, (void *)(intptr_t)c);
        if (rc != 0) { say("cgsbase: cannot create thread %d: %s", c, strerror(rc)); return 2; }
    }
    alarm_checks();
    for (int c = 0; c < CORES; c++) pthread_join(th[c], NULL);
    if (failures) {
        say("cgsbase: FAILED, %d bad", failures);
        return 1;
    }
    say("cgsbase: PASSED on %ld cores with a wild gs base per thread", cores);
    return 0;
}
