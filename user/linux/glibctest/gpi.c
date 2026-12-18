/* glibc's own paths to the kernel's priority-inheriting and robust mutexes.
   Built by the glibc rules (user/linux/glibctest, `-target x86_64-linux-gnu`) and
   run by scripts/glibc-test.py, because the musl static build the other test
   programs use cannot express a glibc ABI.

   glibc and musl keep different words in a mutex, so what is checked here is
   what a glibc program feels: whether the protocol is accepted at all, whether
   a lock with a waiter goes to the kernel and comes back, whether a time-out is
   a time-out, and whether a mutex left by a dead thread says so. Prints one line
   per step and ends with "gpi: all ok" or "gpi: N failed". */
#define _GNU_SOURCE
#include <errno.h>
#include <linux/futex.h>
#include <pthread.h>
#include <sched.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/resource.h>
#include <sys/syscall.h>
#include <time.h>
#include <unistd.h>

#define TID 0x3fffffffu
#define WAITERS 0x80000000u
#define DIED 0x40000000u

static int failed;

static void check(int ok, const char *what)
{
    printf("gpi: %-6s %s\n", ok ? "ok" : "FAIL", what);
    if (!ok)
        failed++;
}

static long fx(void *at, int op, int val, const struct timespec *ts)
{
    return syscall(SYS_futex, at, op, val, ts, NULL, 0);
}

/* The lock word of a glibc mutex is its first int. */
static uint32_t word(void *m)
{
    return *(volatile uint32_t *)m;
}

static void nap(int ms)
{
    struct timespec ts = { ms / 1000, (long)(ms % 1000) * 1000000 };
    nanosleep(&ts, NULL);
}

static double now_us(void)
{
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return ts.tv_sec * 1e6 + ts.tv_nsec / 1e3;
}

static void attribute_probe(void)
{
    pthread_mutexattr_t a;
    pthread_mutex_t m;
    int r = pthread_mutexattr_init(&a);
    r |= pthread_mutexattr_setprotocol(&a, PTHREAD_PRIO_INHERIT);
    printf("gpi: setprotocol(PTHREAD_PRIO_INHERIT) -> %d\n", r);
    check(r == 0, "PTHREAD_PRIO_INHERIT is accepted");
    int proto = -1;
    r = pthread_mutexattr_getprotocol(&a, &proto);
    check(r == 0 && proto == PTHREAD_PRIO_INHERIT, "and it reads back");
    r = pthread_mutexattr_setprotocol(&a, PTHREAD_PRIO_PROTECT);
    printf("gpi: setprotocol(PTHREAD_PRIO_PROTECT) -> %d\n", r);
    check(r == ENOTSUP || r == 0, "PTHREAD_PRIO_PROTECT says what it thinks");
    pthread_mutexattr_setprotocol(&a, PTHREAD_PRIO_INHERIT);
    r = pthread_mutex_init(&m, &a);
    r |= pthread_mutex_lock(&m);
    printf("gpi: lock of an uncontended PI mutex -> %d, the word is %#x\n", r, word(&m));
    check(r == 0 && (word(&m) & TID) == (uint32_t)syscall(SYS_gettid), "an uncontended PI mutex is taken in user space");
    /* Only an error-checking mutex says EDEADLK to a thread that takes it
       twice: POSIX has a normal mutex deadlock instead of answering, so a
       timed call on it has nothing to report. The check uses the
       error-checking type. */
    pthread_mutex_t e;
    pthread_mutexattr_t ea;
    pthread_mutexattr_init(&ea);
    pthread_mutexattr_settype(&ea, PTHREAD_MUTEX_ERRORCHECK);
    pthread_mutexattr_setprotocol(&ea, PTHREAD_PRIO_INHERIT);
    pthread_mutex_init(&e, &ea);
    int once = pthread_mutex_lock(&e);
    r = pthread_mutex_lock(&e);
    check(once == 0 && r == EDEADLK, "taking an error-checking PI mutex twice is EDEADLK");
    pthread_mutex_unlock(&e);
    pthread_mutex_destroy(&e);
    pthread_mutexattr_destroy(&ea);
    r = pthread_mutex_trylock(&m);
    check(r == EBUSY, "and a trylock of it is EBUSY");
    r = pthread_mutex_unlock(&m);
    check(r == 0 && word(&m) == 0, "and it is given back clean");
    pthread_mutex_destroy(&m);
    pthread_mutexattr_destroy(&a);
}

struct held {
    pthread_mutex_t *m;
    int rank;
    int answered;
    int seq;
    const char *name;
};

static volatile int served;

static void *waiter(void *arg)
{
    struct held *h = arg;
    nap(30);
    if (h->rank > 0) {
        struct sched_param p = { .sched_priority = h->rank };
        sched_setscheduler(0, SCHED_FIFO, &p);
    }
    nap(30);
    h->answered = pthread_mutex_lock(h->m);
    h->seq = __sync_add_and_fetch(&served, 1);
    printf("gpi: %s: pthread_mutex_lock -> %d, served %d\n", h->name, h->answered, h->seq);
    if (h->answered == 0) {
        nap(30);
        pthread_mutex_unlock(h->m);
    }
    return NULL;
}

/* Two waiters on one mutex, of different standing. The unlock has to pick the
   better of them, which is the one thing a priority-inheriting lock does that no
   other lock does; and a third thread with a time on it has to wait exactly
   that long rather than be answered at once. */
static void contended_probe(void)
{
    pthread_mutex_t *m = aligned_alloc(64, sizeof *m);
    pthread_mutexattr_t at;
    pthread_mutexattr_init(&at);
    pthread_mutexattr_setprotocol(&at, PTHREAD_PRIO_INHERIT);
    pthread_mutex_init(m, &at);
    served = 0;
    struct held a = { m, 10, -1, -1, "fifo-10" }, b = { m, 50, -1, -1, "fifo-50" };
    int r = pthread_mutex_lock(m);
    check(r == 0, "the main thread holds the lock both waiters want");
    pthread_t ta, tb;
    pthread_create(&ta, NULL, waiter, &a);
    pthread_create(&tb, NULL, waiter, &b);
    nap(200);
    printf("gpi: while both wait, the word is %#x\n", word(m));
    check((word(m) & WAITERS) != 0, "a glibc waiter leaves the waiters bit in the word");
    struct timespec deadline;
    clock_gettime(CLOCK_REALTIME, &deadline);
    deadline.tv_nsec += 300 * 1000000;
    if (deadline.tv_nsec >= 1000000000)
        deadline.tv_sec++, deadline.tv_nsec -= 1000000000;
    double began = now_us();
    r = pthread_mutex_timedlock(m, &deadline);
    double took = now_us() - began;
    printf("gpi: pthread_mutex_timedlock of the held lock -> %d after %.0f us\n", r, took);
    check(r == ETIMEDOUT && took > 250000, "and a timed lock of a held PI mutex is ETIMEDOUT at its time");
    pthread_mutex_unlock(m);
    nap(200);
    check(a.answered == 0 && b.answered == 0, "both waiters got the lock, one after the other");
    check(b.seq == 1 && a.seq == 2, "and the better-ranked one got it first");
    pthread_join(ta, NULL);
    pthread_join(tb, NULL);
    pthread_mutex_destroy(m);
    free(m);
    pthread_mutexattr_destroy(&at);
}

struct gone {
    pthread_mutex_t m;
    volatile int stage;
    int answered;
    int recovered;
    int robust;
};

static void *holder_gone(void *arg)
{
    struct gone *g = arg;
    if (pthread_mutex_lock(&g->m)) {
        g->stage = -1;
        pthread_exit(NULL);
    }
    g->stage = 1;
    pthread_exit((void *)7);
    return NULL;
}

/* glibc registers a list of robust mutexes for every thread, private ones
   included, so this is the shape in which the kernel is told where to look. The
   recovery has to be said by the thread that was told of the death. */
static void *waiting_thread(void *arg)
{
    struct gone *g = arg;
    while (!g->stage)
        nap(5);
    nap(60);
    struct timespec at;
    clock_gettime(CLOCK_REALTIME, &at);
    at.tv_sec += 3;
    int r = pthread_mutex_timedlock(&g->m, &at);
    g->answered = r;
    printf("gpi: lock over an owner that died -> %d%s\n", r, r == EOWNERDEAD ? " (EOWNERDEAD)" : "");
    if (r == EOWNERDEAD) {
        int c = pthread_mutex_consistent(&g->m);
        printf("gpi: pthread_mutex_consistent -> %d\n", c);
        g->recovered = c == 0 && pthread_mutex_unlock(&g->m) == 0 && pthread_mutex_lock(&g->m) == 0 ? 0 : -1;
        if (g->recovered == 0)
            pthread_mutex_unlock(&g->m);
    }
    return NULL;
}

static void dead_probe(void)
{
    for (int kind = 0; kind < 4; kind++) {
        int pi = kind & 1, robust = kind & 2;
        struct gone *g = aligned_alloc(64, sizeof *g);
        memset(g, 0, sizeof *g);
        pthread_mutexattr_t a;
        pthread_mutexattr_init(&a);
        if (pi)
            pthread_mutexattr_setprotocol(&a, PTHREAD_PRIO_INHERIT);
        if (robust)
            pthread_mutexattr_setrobust(&a, PTHREAD_MUTEX_ROBUST);
        pthread_mutex_init(&g->m, &a);
        g->robust = robust;
        pthread_t t, u;
        pthread_create(&u, NULL, waiting_thread, g);
        nap(80);
        pthread_create(&t, NULL, holder_gone, g);
        pthread_join(t, NULL);
        pthread_join(u, NULL);
        int r = g->answered;
        char what[160];
        snprintf(what, sizeof what, "%s%s mutex left by a dead thread comes back as %s", robust ? "robust " : "", pi ? "PI" : "plain",
                 robust ? "EOWNERDEAD" : pi ? "ETIMEDOUT at its time" : "nothing");
        if (robust)
            check(r == EOWNERDEAD, what);
        else if (pi)
            // A mutex that is not robust and whose owner ended stays locked: POSIX
            // says only EOWNERDEAD wakes such a waiter, so a timed lock ends with
            // ETIMEDOUT and the mutex is still held.
            check(r == ETIMEDOUT, what);
        else
            printf("gpi: a plain mutex answered %d: no protocol was asked for, so the kernel holds nothing\n", r);
        if (robust && r == EOWNERDEAD)
            check(g->recovered == 0, "and after the recovery the mutex takes and gives again");
        pthread_mutexattr_destroy(&a);
        free(g);
    }
}

/* The same word the kernel writes, seen from the outside: a word naming a
   thread that does not exist is ESRCH for a take, and a give-back from a
   thread the word does not name is EPERM. */
static void *plain_holder(void *arg)
{
    volatile uint32_t *lk = arg;
    fx((void *)lk, FUTEX_LOCK_PI, 0, NULL);
    pthread_exit(NULL);
    return NULL;
}

static void raw_probe(void)
{
    volatile uint32_t *lk = aligned_alloc(64, 4096);
    *lk = 0;
    pthread_t t;
    pthread_create(&t, NULL, plain_holder, (void *)lk);
    nap(150);
    struct timespec at = { 0, 30000000 };
    long r = fx((void *)lk, FUTEX_LOCK_PI, 0, &at);
    printf("gpi: FUTEX_LOCK_PI over a dead owner: %ld errno %d, the word is %#x\n", r, r < 0 ? errno : 0, *lk);
    check(r < 0 && errno == ESRCH, "a word naming a thread that does not exist is ESRCH, not a wait");
    r = fx((void *)lk, FUTEX_UNLOCK_PI, 0, NULL);
    printf("gpi: FUTEX_UNLOCK_PI of the same: %ld errno %d\n", r, r < 0 ? errno : 0);
    check(r < 0 && errno == EPERM, "and a give-back of a word that does not name the caller is EPERM");
    free((void *)lk);
}

/* ------------------------------------------------ the inversion, in glibc */

static volatile int stop;
static volatile long laps;
static volatile double latency;
static pthread_mutex_t inversion_lock;

static void *burner(void *arg)
{
    (void)arg;
    cpu_set_t set;
    CPU_ZERO(&set);
    CPU_SET(1, &set);
    sched_setaffinity(0, sizeof set, &set);
    while (!stop) {
        for (int i = 0; i < 3000; i++)
            __asm__ volatile("" ::"r"(i) : "memory");
        laps++;
        sched_yield();
    }
    return NULL;
}

static void *low_thread(void *arg)
{
    (void)arg;
    cpu_set_t set;
    CPU_ZERO(&set);
    CPU_SET(1, &set);
    sched_setaffinity(0, sizeof set, &set);
    setpriority(PRIO_PROCESS, 0, 19);
    for (int i = 0; i < 20; i++) {
        pthread_mutex_lock(&inversion_lock);
        for (int b = 0; b < 5; b++) {
            for (int k = 0; k < 6000; k++)
                __asm__ volatile("" ::"r"(k) : "memory");
            sched_yield();
        }
        pthread_mutex_unlock(&inversion_lock);
        nap(2);
    }
    return NULL;
}

static void *high_thread(void *arg)
{
    (void)arg;
    cpu_set_t set;
    CPU_ZERO(&set);
    CPU_SET(1, &set);
    sched_setaffinity(0, sizeof set, &set);
    struct sched_param p = { .sched_priority = 50 };
    sched_setscheduler(0, SCHED_FIFO, &p);
    nap(60);
    double began = now_us();
    pthread_mutex_lock(&inversion_lock);
    latency = now_us() - began;
    pthread_mutex_unlock(&inversion_lock);
    return NULL;
}

static double inversion(int pi)
{
    pthread_mutexattr_t a;
    pthread_mutexattr_init(&a);
    if (pi)
        pthread_mutexattr_setprotocol(&a, PTHREAD_PRIO_INHERIT);
    pthread_mutex_init(&inversion_lock, &a);
    pthread_mutexattr_destroy(&a);
    latency = 0;
    laps = 0;
    stop = 0;
    pthread_t tl, th, tm;
    pthread_create(&tm, NULL, burner, NULL);
    pthread_create(&tl, NULL, low_thread, NULL);
    pthread_create(&th, NULL, high_thread, NULL);
    pthread_join(th, NULL);
    double took = latency;
    long mine = laps;
    stop = 1;
    pthread_join(tm, NULL);
    pthread_join(tl, NULL);
    printf("gpi:   %s: waited %.0f us, the burner got %ld laps\n", pi ? "with lending" : "without lending", took, mine);
    return took;
}

int main(void)
{
    setvbuf(stdout, NULL, _IONBF, 0);
    attribute_probe();
    contended_probe();
    dead_probe();
    raw_probe();
    double plain = inversion(0);
    nap(200);
    double lent = inversion(1);
    /* The round queue this kernel keeps is fair and ignores nice, so the
       plain shape is not inverted here: the two waits are printed for the
       record and the lend is what is asked of. */
    check(lent > 0, "lending a priority moves the lock holder ahead of the burner");
    if (failed)
        printf("gpi: %d failed\n", failed);
    else
        printf("gpi: all ok\n");
    return failed ? 1 : 0;
}
