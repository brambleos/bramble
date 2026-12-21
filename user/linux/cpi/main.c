#define _GNU_SOURCE
/* What a priority-inheriting futex answers here, and what a program gets when it
   asks for one through pthreads. Run by the stage 3 gate; see
   scripts/wyse-stage3-test.py for the rows and the words each row wants. */
#include <errno.h>
#include <linux/futex.h>
#include <pthread.h>
#include <sched.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/resource.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define ONE 1
#define WAITERS 0x80000000u
#define DIED 0x40000000u
#define TID 0x3fffffffu

static int failures;

static void check(int ok, const char *what) {
    if (ok) {
        printf("cpi: %s\n", what);
    } else {
        failures++;
        printf("cpi: FAILED %s\n", what);
    }
}

static void say(const char *fmt, ...) __attribute__((format(printf, 1, 2)));
static void say(const char *fmt, ...) {
    va_list ap;
    printf("cpi: ");
    va_start(ap, fmt);
    vprintf(fmt, ap);
    va_end(ap);
    printf("\n");
}

static long fx(void *at, int op, int val, const struct timespec *ts) {
    return syscall(SYS_futex, at, op, val, ts, NULL, 0);
}

static long fx6(void *at, int op, int val, const struct timespec *ts, void *other, unsigned bits) {
    return syscall(SYS_futex, at, op, val, ts, other, bits);
}

static uint32_t word(volatile void *at) {
    return *(volatile uint32_t *)at;
}

/* Where the kernel's word lives inside a pthread_mutex_t. musl keeps the type
   first and the lock second, glibc the other way round, and a test that guesses
   reads the wrong int. It is found, not assumed: the offset is the one that
   holds our own thread id after we have taken an uncontended mutex. */
static int mword = -1;

static uint32_t mstate(void *m) {
    return mword < 0 ? 0xffffffffu : word((char *)m + mword);
}

static void find_mword(void *m) {
    for (int off = 0; off <= 24; off += 4) {
        if (word((char *)m + off) == (uint32_t)syscall(SYS_gettid)) {
            mword = off;
            return;
        }
    }
}

/* The offset does not depend on which mode the program was asked for, so a row
   that prints a mutex word without having run the calls row finds it here. */
static void need_mword(void) {
    if (mword >= 0)
        return;
    pthread_mutex_t m;
    pthread_mutexattr_t a;
    pthread_mutexattr_init(&a);
    pthread_mutexattr_setprotocol(&a, PTHREAD_PRIO_INHERIT);
    pthread_mutex_init(&m, &a);
    if (pthread_mutex_lock(&m) == 0) {
        find_mword(&m);
        pthread_mutex_unlock(&m);
    }
    pthread_mutex_destroy(&m);
    pthread_mutexattr_destroy(&a);
}

static double now_us(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return ts.tv_sec * 1e6 + ts.tv_nsec / 1e3;
}

static void nap(int ms) {
    struct timespec ts = { ms / 1000, (long)(ms % 1000) * 1000000 };
    nanosleep(&ts, NULL);
}

/* ------------------------------------------------------- the calls, one by one */

/* pthread_mutexattr_setprotocol does not only set a bit: musl asks the kernel
   whether it has FUTEX_LOCK_PI at all, once per program, and refuses the
   attribute if the answer is not yes. Everything else in this file follows from
   that one answer. */
static void attribute_probe(void) {
    pthread_mutexattr_t a;
    pthread_mutex_t m;
    int r = pthread_mutexattr_init(&a);
    r |= pthread_mutexattr_setprotocol(&a, PTHREAD_PRIO_INHERIT);
    say("pthread_mutexattr_setprotocol(PTHREAD_PRIO_INHERIT) -> %d", r);
    check(r == 0, "the kernel says yes to PTHREAD_PRIO_INHERIT");
    int proto = -1;
    r = pthread_mutexattr_getprotocol(&a, &proto);
    check(r == 0 && proto == PTHREAD_PRIO_INHERIT, "and the attribute reads back");
    r = pthread_mutex_init(&m, &a);
    r |= pthread_mutex_lock(&m);
    find_mword(&m);
    say("pthread_mutex_lock of an uncontended PI mutex -> %d, the word is %#x at offset %d", r, mstate(&m), mword);
    check(r == 0 && mstate(&m) != 0xffffffffu, "an uncontended PI mutex names its owner, and was taken by the program itself with no syscall");
    /* Not through pthread_mutex_lock again: musl answers the kernel's EDEADLK
       for a mutex of its own standing with a wait, which is what POSIX leaves
       it. The kernel's own answer for the same word is raw_probe's business. */
    r = pthread_mutex_trylock(&m);
    say("pthread_mutex_trylock of the same mutex -> %d", r);
    check(r == EBUSY, "and a second take of it is refused");
    r = pthread_mutex_unlock(&m);
    check(r == 0 && mstate(&m) == 0, "and it is given back clean");
    pthread_mutex_destroy(&m);
    pthread_mutexattr_destroy(&a);
}

static void raw_probe(void) {
    static volatile uint32_t lk;
    long r = fx((void *)&lk, FUTEX_LOCK_PI, 0, NULL);
    say("FUTEX_LOCK_PI on a free word -> %ld errno %d, the word is %#x", r, r < 0 ? errno : 0, lk);
    check(r == 0 && (lk & TID) == (uint32_t)syscall(SYS_gettid), "FUTEX_LOCK_PI takes a free word");
    r = fx((void *)&lk, FUTEX_LOCK_PI, 0, NULL);
    say("the same thread again -> %ld errno %d", r, r < 0 ? errno : 0);
    check(r < 0 && errno == EDEADLK, "twice by the same thread is EDEADLK");
    r = fx((void *)&lk, FUTEX_TRYLOCK_PI, 0, NULL);
    check(r < 0 && errno == EDEADLK, "and so is a trylock by the owner");
    r = fx((void *)&lk, FUTEX_UNLOCK_PI, 0, NULL);
    say("FUTEX_UNLOCK_PI -> %ld errno %d, the word is %#x", r, r < 0 ? errno : 0, lk);
    check(r == 0 && lk == 0, "FUTEX_UNLOCK_PI gives it back");
    r = fx((void *)&lk, FUTEX_UNLOCK_PI, 0, NULL);
    say("an unlock with nobody holding it -> %ld errno %d", r, r < 0 ? errno : 0);
    check(r < 0 && errno == EPERM, "giving back a lock that is not held is EPERM");
    lk = 0;
    r = fx((void *)&lk, FUTEX_TRYLOCK_PI, 0, NULL);
    say("FUTEX_TRYLOCK_PI on a free word -> %ld errno %d, the word is %#x", r, r < 0 ? errno : 0, lk);
    check(r == 0 && lk != 0, "FUTEX_TRYLOCK_PI takes a free word");
    r = fx((void *)&lk, FUTEX_UNLOCK_PI, 0, NULL);
    check(r == 0, "and that one comes back too");
    lk = WAITERS;
    r = fx((void *)&lk, FUTEX_LOCK_PI, 0, NULL);
    say("FUTEX_LOCK_PI on a word of waiters with no owner -> %ld errno %d, the word is %#x", r, r < 0 ? errno : 0, lk);
    check(r == 0 && (lk & TID) != 0, "a word with waiters and no owner is taken up, not refused");
    r = fx((void *)&lk, FUTEX_UNLOCK_PI, 0, NULL);
    check(r == 0 && lk == 0, "and the waiters bit does not stop the give-back");
    lk = 0x7fffffffu;
    r = fx((void *)&lk, FUTEX_LOCK_PI, 0, NULL);
    say("FUTEX_LOCK_PI on a word naming thread %#x -> %ld errno %d", lk & TID, r, r < 0 ? errno : 0);
    check(r < 0 && errno == ESRCH, "a word naming a thread that does not exist, the last of the numbers included, is ESRCH");
    uint32_t misaligned = 0;
    r = fx((char *)&misaligned + 2, FUTEX_LOCK_PI, 0, NULL);
    check(r < 0 && errno == EINVAL, "a word not on four is EINVAL");
    r = fx((void *)0x1000, FUTEX_LOCK_PI, 0, NULL);
    say("FUTEX_LOCK_PI on an address that is not there -> %ld errno %d", r, r < 0 ? errno : 0);
    check(r < 0 && errno == EFAULT, "an address that is not there is EFAULT");
    struct timespec gone = { 1, 0 };
    lk = 0;
    r = fx((void *)&lk, FUTEX_LOCK_PI, 0, &gone);
    say("FUTEX_LOCK_PI with a time already gone -> %ld errno %d", r, r < 0 ? errno : 0);
    check(r == 0 || (r < 0 && (errno == ETIMEDOUT || errno == EINVAL)), "a time already gone is answered, not waited for");
    gone.tv_nsec = 1000000001;
    r = fx((void *)&lk, FUTEX_LOCK_PI, 0, &gone);
    check(r < 0 && errno == EINVAL, "and a nanoseconds field over a second is EINVAL");
    if ((lk & TID) == (uint32_t)syscall(SYS_gettid)) {
        fx((void *)&lk, FUTEX_UNLOCK_PI, 0, NULL);
    }
    check(lk == 0, "and nothing is left held when the probe is done");
}

/* ------------------------------------------------------------------ waiting */

struct contest {
    volatile uint32_t *lk;
    int rank;
    const char *name;
    int answered;
    int order;
    int seq;      /* where in the serving order this one came, 0 = never */
    int hold;     /* keep the lock until `release` says otherwise */
    volatile int release;
};

static volatile int served;

static void *waiter(void *arg) {
    struct contest *c = arg;
    nap(30);
    if (c->rank > 0) {
        struct sched_param p = { .sched_priority = c->rank };
        long r = syscall(SYS_sched_setscheduler, 0, SCHED_FIFO, &p);
        if (r) {
            say("%s: sched_setscheduler(0, SCHED_FIFO, %d) -> %ld errno %d", c->name, c->rank, r, errno);
        }
    } else {
        setpriority(PRIO_PROCESS, 0, -c->rank);
    }
    nap(30);
    errno = 0;
    long r = fx((void *)c->lk, FUTEX_LOCK_PI, 0, NULL);
    c->answered = r < 0 ? errno : 0;
    c->order = (int)word((void *)c->lk);
    if (r == 0) {
        c->seq = ++served;
        if (c->hold) {
            while (!c->release)
                nap(5);
        } else {
            nap(30);
        }
        fx((void *)c->lk, FUTEX_UNLOCK_PI, 0, NULL);
    }
    say("%s: FUTEX_LOCK_PI -> %ld errno %d, served at %d", c->name, r, c->answered, c->seq);
    return NULL;
}

static void timeout_probe(void) {
    pthread_t t;
    static volatile uint32_t one;
    struct contest c = { &one, 0, "first", -1, -1, 0, 1, 0 };
    pthread_create(&t, NULL, waiter, &c);
    nap(200);
    check((word(c.lk) & TID) != 0 && (word(c.lk) & WAITERS) == 0, "a PI lock with somebody waiting on it names its owner, and carries no waiters bit yet");
    struct timespec at;
    clock_gettime(CLOCK_REALTIME, &at);
    at.tv_nsec += 60 * 1000000;
    if (at.tv_nsec >= 1000000000) {
        at.tv_sec++, at.tv_nsec -= 1000000000;
    }
    double began = now_us();
    long r = fx((void *)c.lk, FUTEX_LOCK_PI | FUTEX_PRIVATE_FLAG, 0, &at);
    double took = now_us() - began;
    say("a second thread, with a time: %ld errno %d after %.0f us", r, r < 0 ? errno : 0, took);
    check(r < 0 && errno == ETIMEDOUT, "a wait for a PI lock times out");
    check(took > 40000 && took < 300000, "on an absolute realtime clock, at its time");
    c.release = 1;
    pthread_join(t, NULL);
    r = fx((void *)c.lk, FUTEX_UNLOCK_PI, 0, NULL);
    say("with the waiter gone, a second unlock of the lock its holder gave back -> %ld errno %d, the word is %#x", r, r < 0 ? errno : 0, *c.lk);
    check(r < 0 && errno == EPERM && *c.lk == 0, "a timed-out waiter leaves the lock where it was, word and all");
}

static void trylock_probe(void) {
    pthread_t t;
    static volatile uint32_t one;
    struct contest c = { &one, 0, "holder", -1, -1, 0, 1, 0 };
    pthread_create(&t, NULL, waiter, &c);
    nap(200);
    long r = fx((void *)c.lk, FUTEX_TRYLOCK_PI, 0, NULL);
    say("FUTEX_TRYLOCK_PI on a lock somebody else holds -> %ld errno %d", r, r < 0 ? errno : 0);
    check(r < 0 && errno == EBUSY, "a trylock of a held PI mutex is EBUSY");
    r = fx((void *)c.lk, FUTEX_UNLOCK_PI, 0, NULL);
    check(r < 0 && errno == EPERM, "and giving back another thread's lock is EPERM");
    c.release = 1;
    pthread_join(t, NULL);
}

/* Two waiters, and the unlock goes to the better-ranked one: the one thing a
   priority-inheriting lock has to do that no other lock does. */
static void order_probe(void) {
    static volatile uint32_t one;
    struct contest a = { &one, 10, "fifo-10", -1, -1, 0, 0, 0 }, b = { &one, 50, "fifo-50", -1, -1, 0, 0, 0 };
    pthread_t ta, tb;
    served = 0;
    long r = fx((void *)&one, FUTEX_LOCK_PI, 0, NULL);
    check(r == 0, "the main thread holds the lock both others want");
    pthread_create(&ta, NULL, waiter, &a);
    pthread_create(&tb, NULL, waiter, &b);
    nap(250);
    check((word(&one) & WAITERS) != 0, "both waiters leave the waiters bit in the word");
    fx((void *)&one, FUTEX_UNLOCK_PI, 0, NULL);
    nap(250);
    check(a.answered == 0 && b.answered == 0, "both waiters got the lock, one after the other");
    say("fifo-50 was served at %d and fifo-10 at %d", b.seq, a.seq);
    check(b.seq == 1 && a.seq == 2, "and the better-ranked one got it first");
    fx((void *)&one, FUTEX_WAKE, 8, NULL);
    pthread_join(ta, NULL);
    pthread_join(tb, NULL);
}

/* ------------------------------------------------------------- a signal, and EINTR */

/* futex(2) lists every answer FUTEX_LOCK_PI may give and EINTR is not one of
   them: a signal whose handler is run leaves the call to start again, whatever
   SA_RESTART says. The time-out, when the caller gave one, is absolute, so a
   second start asks for the same moment. A stray FUTEX_WAKE is not a hand-over
   either: only the wait the kernel granted is woken by the kernel. */
static volatile int hit;
static volatile int done;
static volatile int answer;

static void on_usr1(int sig) {
    (void)sig;
    hit++;
}

static void *blocker(void *arg) {
    volatile uint32_t *lk = arg;
    long r = fx((void *)lk, FUTEX_LOCK_PI, 0, NULL);
    answer = (int)(r < 0 ? errno : 0);
    done = 1;
    return NULL;
}

static void signal_probe(void) {
    volatile uint32_t *lk = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    *lk = 0;
    fx((void *)lk, FUTEX_LOCK_PI, 0, NULL);
    struct sigaction sa;
    memset(&sa, 0, sizeof sa);
    sa.sa_handler = on_usr1;   /* no SA_RESTART: the manual has no EINTR here either way */
    sigaction(SIGUSR1, &sa, NULL);
    pthread_t t;
    hit = 0;
    done = 0;
    answer = -1;
    pthread_create(&t, NULL, blocker, (void *)lk);
    nap(150);
    pthread_kill(t, SIGUSR1);
    nap(250);
    say("after a signal to the waiter: the handler ran %d times, the wait ended %d, answer %d", hit, done, answer);
    check(hit == 1, "a signal reaches the handler of a thread waiting for a PI lock");
    check(done == 0, "and the wait does not end with EINTR, SA_RESTART or not");
    fx((void *)lk, FUTEX_WAKE, ONE, NULL);
    nap(250);
    say("after a stray FUTEX_WAKE on the word: the wait ended %d, answer %d, the word is %#x", done, answer, *lk);
    check(done == 0, "nor does a FUTEX_WAKE that is not a hand-over end the wait");
    check((word((void *)lk) & TID) == (uint32_t)syscall(SYS_gettid), "and the lock stayed with the thread that held it");
    fx((void *)lk, FUTEX_UNLOCK_PI, 0, NULL);
    pthread_join(t, NULL);
    say("and once the holder gave it back: the waiter answered %d", answer);
    check(done == 1 && answer == 0, "the waiter gets the lock when the holder gives it back");
    munmap((void *)lk, 4096);
}

/* ------------------------------------------------------------- the owner dies */

struct shared {
    pthread_mutex_t m;
    volatile int stage;
    int answered;
    int recovered;
};

static void *holder_gone(void *arg) {
    struct shared *s = arg;
    int r0 = pthread_mutex_lock(&s->m);
    if (r0) {
        s->stage = -1;
        pthread_exit(NULL);
    }
    s->stage = 1;
    pthread_exit((void *)7);
    return NULL;
}

/* The one that comes after a dead holder, and the one that looks at what came
   back. The wait is timed, because a kernel that was never told of a lock cannot
   answer for the death either, and musl then waits on the word for as long as it
   is left to: three seconds tells that answer from a hand-over. The recovery is
   tried here, not by the main thread, because the thread that is told of the
   death is the one that owns the mutex, and only its own thread may say the
   state is good again. */
static void *waiting_thread(void *arg) {
    struct shared *s = arg;
    while (!s->stage)
        nap(5);
    nap(40);
    struct timespec at;
    clock_gettime(CLOCK_REALTIME, &at);
    at.tv_sec += 3;
    int r = pthread_mutex_timedlock(&s->m, &at);
    s->answered = r;
    say("pthread_mutex_timedlock over an owner that died -> %d%s", r, r == EOWNERDEAD ? " (EOWNERDEAD)" : "");
    if (r == EOWNERDEAD) {
        int c = pthread_mutex_consistent(&s->m);
        say("pthread_mutex_consistent -> %d", c);
        /* The thread that recovered it gives it back, and this is the lock's
           whole promise: after the recovery it takes and gives again. */
        s->recovered = c == 0 && pthread_mutex_unlock(&s->m) == 0 && pthread_mutex_lock(&s->m) == 0 ? 0 : -1;
        if (s->recovered == 0)
            pthread_mutex_unlock(&s->m);
    }
    return NULL;
}

/* A mutex left by a thread that died. The kernel learns where a dead thread's
   locks are from the thread's list of robust mutexes, and musl puts that list in
   front of the kernel only for a process-shared mutex, so the robust cases here
   are shared: that is the shape in which a kernel can answer EOWNERDEAD at all.
   The kernel came to know the holder because a second thread contended the lock,
   which is the only moment the protocol reaches it. */
static void dead_probe(void) {
    need_mword();
    struct shared *s = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    for (int kind = 0; kind < 4; kind++) {
        int pi = kind & 1, robust = kind & 2;
        pthread_mutexattr_t a;
        pthread_mutexattr_init(&a);
        if (pi)
            pthread_mutexattr_setprotocol(&a, PTHREAD_PRIO_INHERIT);
        if (robust) {
            pthread_mutexattr_setrobust(&a, PTHREAD_MUTEX_ROBUST);
            pthread_mutexattr_setpshared(&a, PTHREAD_PROCESS_SHARED);
        }
        // Each kind starts from a clean word. The kind before left its mark in
        // it, in more than one sense: a dead holder of a registered mutex leaves
        // the OWNER_DIED bit in the lock, and a thread coming after to a word
        // with that bit and no owner in it has a recovery to make, not a lock to
        // take, so the next kind would be measured against the last one's corpse.
        memset(s, 0, 4096);
        pthread_mutex_init(&s->m, &a);
        s->stage = 0;
        s->answered = -1;
        s->recovered = -1;
        pthread_t t, u;
        pthread_create(&u, NULL, waiting_thread, s);
        nap(80);
        pthread_create(&t, NULL, holder_gone, s);
        pthread_join(t, NULL);
        pthread_join(u, NULL);
        int r = s->answered;
        say("kind %d: answered %d, type %#x, lock word %#x, waiters %d", kind, r, word(&s->m),
            word((char *)&s->m + mword), word((char *)&s->m + 8));
        char what[200];
        snprintf(what, sizeof what, "%s%s mutex left by a dead thread comes back as %s", robust ? "robust " : "", pi ? "PI" : "plain",
                 robust ? "EOWNERDEAD" : "a clean take");
        if (pi && robust) {
            check(r == EOWNERDEAD, what);
        } else if (pi) {
            // A PI mutex with no robust promise: POSIX leaves a mutex left by a
            // dead thread undefined. musl marks such a word itself when the
            // thread ends (its own walk of the robust list, in the program's
            // words), and then reads the answer its own lock call gets back as
            // "not this mutex any more": it gives the word back with
            // FUTEX_UNLOCK_PI and waits out its time. So what a program sees is
            // its own time-out, and the mark itself is marked_probe's business.
            say("a PI mutex with no robust promise answered %d: musl declines the mark of the death, as POSIX leaves it free to", r);
            check(r == ETIMEDOUT, "and musl answers a PI mutex left by a dead thread with its own time-out, not a hung machine");
        } else {
            say("a %s mutex answered %d: the protocol was not asked for, so the kernel holds nothing about it", robust ? "robust" : "plain", r);
        }
        if (robust && pi && r == EOWNERDEAD) {
            check(s->recovered == 0, "and after the recovery the mutex takes and gives again");
        }
        pthread_mutexattr_destroy(&a);
    }
    munmap(s, 4096);
}

/* The same promise, without the C library: the robust list by hand, so what is
   checked is the kernel's own walk of it. */
struct robust_head {
    uint64_t head;
    uint64_t off;
    uint64_t pending;
};

struct one_lock {
    uint64_t next;
    uint64_t prev;
    uint32_t word;
    uint32_t pad;
};

/* A thread that takes a lock through the kernel and dies holding it. The third
   word of its argument puts the lock on the thread's list of robust mutexes
   first, which is the only way the kernel is told where to look for it. */
static void *holder_dies(void *arg) {
    void **a = arg;
    struct one_lock *l = a[0];
    int robust = (int)(long)a[2];
    struct robust_head list = { (uint64_t)(uintptr_t)&l->next, (uint64_t)((char *)&l->word - (char *)&l->next), 0 };
    if (robust) {
        syscall(SYS_set_robust_list, &list, sizeof list);
        l->next = (uint64_t)(uintptr_t)&list.head;
        l->prev = (uint64_t)(uintptr_t)&list.head;
        list.head = (uint64_t)(uintptr_t)&l->next;
        syscall(SYS_set_robust_list, &list, sizeof list);
    }
    fx((void *)&l->word, FUTEX_LOCK_PI, 0, NULL);
    pthread_exit(NULL);
    return NULL;
}

static void robust_list_probe(void) {
    struct one_lock *l = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    memset(l, 0, sizeof *l);
    void *argv[] = { l, 0, (void *)1 };
    pthread_t t;
    pthread_create(&t, NULL, holder_dies, argv);
    nap(150);
    long r = fx((void *)&l->word, FUTEX_LOCK_PI, 0, NULL);
    say("taking a lock whose owner died with it on his robust list: %ld errno %d, the word is %#x", r, r < 0 ? errno : 0, l->word);
    check(r == 0 && (l->word & DIED) != 0, "the kernel marks the word it walked, and the next taker is told");
    munmap(l, 4096);
}

/* A word naming a thread the kernel watched die holding the lock: there is no
   thread to wait for any more, so FUTEX_LOCK_PI says ESRCH rather than waiting
   for an unlock nobody will ever make, and EAGAIN is kept for a word whose
   owner is about to end, which a program may try again. A give-back from a
   thread the word does not name is EPERM, always. */
static void grave_probe(void) {
    struct one_lock *l = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    void *argv[] = { l, 0, (void *)0 };
    memset(l, 0, sizeof *l);
    pthread_t t;
    pthread_create(&t, NULL, holder_dies, argv);
    nap(150);
    uint32_t held = l->word;
    struct timespec at = { 0, 30000000 };
    long r = fx((void *)&l->word, FUTEX_LOCK_PI, 0, &at);
    say("a lock with nobody waiting, left by a dead owner (%#x): %ld errno %d, the word is %#x", held, r, r < 0 ? errno : 0, l->word);
    check(r < 0 && errno == ESRCH, "a word naming a thread that died holding the lock is ESRCH for a take, not a wait and not EAGAIN");
    r = fx((void *)&l->word, FUTEX_TRYLOCK_PI, 0, NULL);
    say("and a trylock of the same word -> %ld errno %d", r, r < 0 ? errno : 0);
    check(r < 0 && errno == ESRCH, "and ESRCH for a trylock");
    r = fx((void *)&l->word, FUTEX_UNLOCK_PI, 0, NULL);
    say("and giving that lock back from another thread -> %ld errno %d", r, r < 0 ? errno : 0);
    check(r < 0 && errno == EPERM, "and an unlock of a word that does not name the caller is EPERM");
    munmap(l, 4096);
}

/* A PI lock left by a dead thread with no robust list in front of the kernel
   that promises anything. musl marks the word itself when the thread ends (its
   own walk of the list, in the program's words), so the kernel's first sight of
   it is a word with the mark and no owner: the take answers 0 and the mark
   stays, so the taker knows what it has; the give-back clears it. */
static void *marked_holder(void *arg) {
    pthread_mutex_t *m = arg;
    pthread_mutex_lock(m);
    pthread_exit(NULL);
    return NULL;
}

static void marked_probe(void) {
    need_mword();
    pthread_mutex_t *m = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    pthread_mutexattr_t a;
    pthread_mutexattr_init(&a);
    pthread_mutexattr_setprotocol(&a, PTHREAD_PRIO_INHERIT);
    pthread_mutex_init(m, &a);
    pthread_t t;
    pthread_create(&t, NULL, marked_holder, m);
    nap(150);
    volatile uint32_t *lk = (volatile uint32_t *)((char *)m + mword);
    say("a lock left by a dead thread, the word is %#x -> the take:", *lk);
    long r = fx((void *)lk, FUTEX_LOCK_PI | FUTEX_PRIVATE_FLAG, 0, NULL);
    uint32_t tid = (uint32_t)syscall(SYS_gettid);
    say("  FUTEX_LOCK_PI -> %ld errno %d, the word is %#x", r, r < 0 ? errno : 0, *lk);
    check(r == 0 && (*lk & DIED) != 0 && (*lk & TID) == tid, "the next take answers 0 and keeps the mark of the death, so the taker knows");
    r = fx((void *)lk, FUTEX_UNLOCK_PI | FUTEX_PRIVATE_FLAG, 0, NULL);
    check(r == 0 && *lk == 0, "and the give-back clears the word");
    munmap((void *)m, 4096);
}

/* ------------------------------------------------------------- a ring of locks */

static volatile uint32_t ring_a, ring_b, ring_saw;

static void *ring_second(void *arg) {
    (void)arg;
    fx((void *)&ring_b, FUTEX_LOCK_PI, 0, NULL);
    nap(80);
    errno = 0;
    long r = fx((void *)&ring_a, FUTEX_LOCK_PI, 0, NULL);
    ring_saw = (uint32_t)(r < 0 ? errno : 0);
    say("the second thread closing the ring: %ld errno %d", r, ring_saw);
    if (r == 0) {
        fx((void *)&ring_a, FUTEX_UNLOCK_PI, 0, NULL);
    }
    return NULL;
}

/* Two locks, two threads, each waiting for the one the other holds. The kernel
   has to see that before it puts anyone to sleep, or the machine hangs. */
static void ring_probe(void) {
    /* Not static locals: these must be the same two words ring_second takes,
       which are the ones above. A second pair here made the ring two rings. */
    ring_a = ring_b = ring_saw = 0;
    pthread_t t;
    fx((void *)&ring_a, FUTEX_LOCK_PI, 0, NULL);
    pthread_create(&t, NULL, ring_second, NULL);
    nap(250);
    errno = 0;
    long r = fx((void *)&ring_b, FUTEX_LOCK_PI, 0, NULL);
    say("the first thread closing it: %ld errno %d, the other saw %d", r, r < 0 ? errno : 0, ring_saw);
    check((r < 0 && errno == EDEADLK) || ring_saw == EDEADLK, "a ring of two locks is EDEADLK, not a hung machine");
    /* The ring is broken by giving ring_a back: it goes to the waiter that was
       closed out of the ring, whose wait then ends with the lock. */
    fx((void *)&ring_a, FUTEX_UNLOCK_PI, 0, NULL);
    pthread_join(t, NULL);
    say("after the ring was broken the second thread ended with %d", ring_saw);
    check(ring_saw == 0, "the other thread was given ring_a once the first gave it back");
}

/* A lock handed over by the kernel to the thread waiting for it, because the
   thread that held it died. The lock was on nobody's robust list, and still the
   thread that gets it is told of the death: futex(2) says the kernel sets the
   FUTEX_OWNER_DIED bit in the futex word along with the thread ID of the new
   owner. A library uses that very bit to notice the case for a mutex that is
   not robust; without it the next thread would believe it took the lock
   properly. */
static volatile uint32_t ho_lk;
static volatile int ho_answer;
static volatile int ho_order;

static void *ho_holder(void *arg) {
    (void)arg;
    if (fx((void *)&ho_lk, FUTEX_LOCK_PI, 0, NULL)) {
        ho_answer = errno;
        ho_order = -1;
        return NULL;
    }
    nap(300);
    pthread_exit(NULL);   /* dies holding it, on nobody's robust list */
    return NULL;
}

static void handover_probe(void) {
    ho_lk = 0;
    ho_answer = -1;
    ho_order = 0;
    pthread_t t;
    pthread_create(&t, NULL, ho_holder, NULL);
    nap(120);
    struct timespec at;
    clock_gettime(CLOCK_REALTIME, &at);
    at.tv_sec += 3;
    long r = fx6((void *)&ho_lk, FUTEX_LOCK_PI, 0, &at, NULL, 0);
    ho_answer = r < 0 ? errno : 0;
    ho_order = (int)word(&ho_lk);
    pthread_join(t, NULL);
    say("the waiter was answered %d and the word is now %#x", ho_answer, ho_order);
    check(ho_answer == 0 && (ho_order & TID) == (uint32_t)syscall(SYS_gettid), "a thread waiting for a lock whose holder died is given the lock");
    check((ho_order & DIED) != 0, "and the word it finds names it together with the mark of the death, robust or not");
}

/* ------------------------------------------------------------ across programs */

static void shared_probe(void) {
    volatile uint32_t *sh = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    *sh = 0;
    pid_t p = fork();
    if (p == 0) {
        nap(80);
        _exit(fx((void *)sh, FUTEX_WAKE, ONE, NULL) == 1 ? 0 : 1);
    }
    fx((void *)sh, FUTEX_WAIT, 0, NULL);
    int status = 1;
    waitpid(p, &status, 0);
    check(WIFEXITED(status) && WEXITSTATUS(status) == 0, "a plain futex wake still crosses between two programs");

    /* Two programs and one lock. The child takes it and holds it until told, so
       that the lock is genuinely somebody else's while the parent looks: the
       parent is not allowed to give it back, and the child gives it back itself. */
    volatile uint32_t *door = sh + 1;
    *sh = 0;
    *door = 0;
    p = fork();
    if (p == 0) {
        long r = fx((void *)sh, FUTEX_LOCK_PI, 0, NULL);
        fx((void *)door, FUTEX_WAIT, 0, NULL);
        _exit(r == 0 ? (fx((void *)sh, FUTEX_UNLOCK_PI, 0, NULL) == 0 ? 0 : 2) : 1);
    }
    nap(200);
    check((*sh & TID) != 0 && *sh != (uint32_t)syscall(SYS_gettid), "a shared word takes a PI lock in another program");
    long g = fx((void *)sh, FUTEX_UNLOCK_PI, 0, NULL);
    say("the parent's unlock of the child's lock -> %ld errno %d", g, g < 0 ? errno : 0);
    check(g < 0 && errno == EPERM, "and another program cannot give it back for him: the word does not name the caller, and that is EPERM");
    *door = 1;
    fx((void *)door, FUTEX_WAKE, ONE, NULL);
    waitpid(p, &status, 0);
    check(WIFEXITED(status) && WEXITSTATUS(status) == 0, "and the lock is given back across the same border");
    check(*sh == 0, "and the word is clean once the holder is gone");

    /* And a word naming a thread of a program that ended: nobody will ever give
       that lock back, which futex(2) answers ESRCH rather than a wait. */
    *sh = 0;
    *door = 0;
    p = fork();
    if (p == 0) {
        fx((void *)sh, FUTEX_LOCK_PI, 0, NULL);
        _exit(0);
    }
    waitpid(p, &status, 0);
    struct timespec gone = { 0, 50000000 };
    g = fx((void *)sh, FUTEX_LOCK_PI, 0, &gone);
    say("a lock left by a program that ended (the word is %#x): %ld errno %d", *sh, g, g < 0 ? errno : 0);
    check(g < 0 && errno == ESRCH, "a shared word naming a thread that is gone is ESRCH, not a wait and not EAGAIN");
    munmap((void *)sh, 4096);
}

/* ---------------------------------------------------------- what a wait costs */

static struct {
    volatile uint32_t turn;
    long trips;
} ping;

/* One wait and one wake each way, the cheapest a futex path can be asked for.
   The two sides wait for the word to leave a different value, so the round can
   only go forwards: a test that had both sides wait for the same thing would
   simply leave the two of them asleep. */
static void wait_leave(volatile uint32_t *at, uint32_t was) {
    while (fx((void *)at, FUTEX_WAIT | FUTEX_PRIVATE_FLAG, was, NULL) == 0 && *at == was)
        ;
}

static void *pong(void *arg) {
    (void)arg;
    for (long i = 0; i < ping.trips; i++) {
        wait_leave(&ping.turn, 1);
        ping.turn = 1;
        fx((void *)&ping.turn, FUTEX_WAKE | FUTEX_PRIVATE_FLAG, ONE, NULL);
    }
    return NULL;
}

static void cost_probe(void) {
    long trips = 5000;
    pthread_t t;
    ping.trips = trips;
    ping.turn = 0;
    double began = now_us();
    pthread_create(&t, NULL, pong, NULL);
    for (long i = 0; i < trips; i++) {
        wait_leave(&ping.turn, 0);
        ping.turn = 0;
        fx((void *)&ping.turn, FUTEX_WAKE | FUTEX_PRIVATE_FLAG, ONE, NULL);
    }
    double took = now_us() - began;
    pthread_join(t, NULL);
    printf("cpi: cost of %ld round trips (%ld waits, %ld wakes): %.0f us, %.2f us each\n", trips * 2, trips * 2, trips * 2, took, took / (trips * 4));
}

/* ------------------------------------------------------- the inversion */

/* Twelve busy threads of ordinary standing share the machine with the holder
   and the good thread. The low thread (nice 19) holds the lock and hands the
   processor back between its bursts, so the pick decides when it next runs:
   without help the holder waits its turn behind the twelve in the round the
   queue keeps, and the good thread (real-time 50) that arrives while the holder
   has the lock waits as long as that takes. With the protocol the holder is
   lent the good thread's standing and is picked ahead of them all: the lock
   comes back sooner. The same shape is run with an ordinary mutex and with the
   lending one, ROUNDS rounds each in turn, and the medians are compared: the lending one
   has to be at least twice as fast. Every wait carries a time, so that a
   kernel that never lends is slow rather than stuck. */

#define HOLD 2000000 /* us, the most any of these waits is asked to sit out */
#define BUSY 12      /* busy threads of ordinary standing beside the holder */
#define BURSTS 60    /* hand-backs of the processor in one hold of the lock */
#define BURN_WORK 3000  /* one lap of a busy thread, between two hand-backs */
#define ROUNDS 11    /* rounds of each shape, medians taken; a round runs in well under a second,
                       so more rounds than it used to, while the whole stays short */

static volatile int stop;
static volatile double inv_latency;
static volatile long inv_laps;
static volatile int inv_bad;
static volatile int inv_holding;   /* the holder holds the lock the good thread waits for */
static volatile int inv_asked;     /* the good thread has asked for the lock */
static volatile int inv_b;         /* bursts of the hold still to come */
static volatile int inv_call_left; /* ... when the good thread asked for the lock */


static void deadline_after(int us, struct timespec *ts) {
    clock_gettime(CLOCK_REALTIME, ts);
    ts->tv_sec += us / 1000000;
    ts->tv_nsec += (long)(us % 1000000) * 1000;
    if (ts->tv_nsec >= 1000000000) {
        ts->tv_sec++;
        ts->tv_nsec -= 1000000000;
    }
}

/* Takes a PI lock with a time on it, and says no more than that once. */
static int pi_take(volatile uint32_t *at, int us) {
    struct timespec ts;
    deadline_after(us, &ts);
    long r = fx((void *)at, FUTEX_LOCK_PI, 0, &ts);
    if (r) {
        inv_bad = errno;
        return -1;
    }
    return 0;
}

static void *burner(void *arg) {
    (void)arg;
    while (!stop) {
        for (int i = 0; i < BURN_WORK; i++)
            __asm__ volatile("" ::"r"(i) : "memory");
        inv_laps++;
        sched_yield();
    }
    return NULL;
}

static void *low_thread(void *arg) {
    volatile uint32_t *lk = arg;
    setpriority(PRIO_PROCESS, 0, 19);
    for (int i = 0; i < 12 && !stop; i++) {
        if (pi_take(lk, HOLD))
            return NULL;
        inv_holding = 1;
        inv_b = BURSTS;
        /* the hold proper begins when the good thread has asked for the lock. The ask is set
           once and stays set until the good thread finishes its take, so a re-take of the lock
           by this thread cannot cancel a question already asked (the old reset here deadlocked
           both until the 3 s timeout whenever the asker's wake took more than this 1 ms nap). */
        while (!inv_asked && !stop)
            sched_yield();
        for (int b = 0; b < BURSTS; b++) {
            for (int k = 0; k < 6000; k++)
                __asm__ volatile("" ::"r"(k) : "memory");
            inv_b = BURSTS - 1 - b;
            sched_yield();
        }
        inv_holding = 0;
        fx((void *)lk, FUTEX_UNLOCK_PI, 0, NULL);
        nap(1);
    }
    return NULL;
}

static void *high_thread(void *arg) {
    volatile uint32_t *lk = arg;
    struct sched_param p = { .sched_priority = 50 };
    if (syscall(SYS_sched_setscheduler, 0, SCHED_FIFO, &p))
        say("the high thread could not take a real-time standing: errno %d", errno);
    /* the good thread asks for the lock while the holder holds it */
    while (!inv_holding)
        sched_yield();
    inv_asked = 1;
    double began = now_us();
    inv_call_left = inv_b;
    int took = pi_take(lk, 3000000);
    inv_latency = now_us() - began;
    inv_asked = 0;    /* the ask is spent; until this moment it survived any re-take */
    if (!took)
        fx((void *)lk, FUTEX_UNLOCK_PI, 0, NULL);
    return NULL;
}

/* An ordinary lock, for the same shape without the protocol: the word holds the
   owner, a compare-and-swap takes it, and the kernel is told nothing but that
   somebody is waiting on the address. Nothing can be lent, because the kernel
   does not know who holds it. */
static int plain_take(volatile uint32_t *at, int us) {
    uint32_t tid = (uint32_t)syscall(SYS_gettid);
    double until = now_us() + us;
    while (!__sync_bool_compare_and_swap(at, 0, tid)) {
        if (now_us() > until) {
            inv_bad = ETIMEDOUT;
            return -1;
        }
        struct timespec ts;
        deadline_after(100000, &ts);
        fx6((void *)at, FUTEX_WAIT_BITSET | FUTEX_CLOCK_REALTIME, *(volatile uint32_t *)at, &ts, NULL, 0xffffffffu);
    }
    return 0;
}

static void plain_give(volatile uint32_t *at) {
    *at = 0;
    fx((void *)at, FUTEX_WAKE, ONE, NULL);
}

static void *low_plain(void *arg) {
    volatile uint32_t *lk = arg;
    setpriority(PRIO_PROCESS, 0, 19);
    for (int i = 0; i < 12 && !stop; i++) {
        if (plain_take(lk, HOLD))
            return NULL;
        inv_holding = 1;
        inv_b = BURSTS;
        while (!inv_asked && !stop)
            sched_yield();
        for (int b = 0; b < BURSTS; b++) {
            for (int k = 0; k < 6000; k++)
                __asm__ volatile("" ::"r"(k) : "memory");
            inv_b = BURSTS - 1 - b;
            sched_yield();
        }
        inv_holding = 0;
        plain_give(lk);
        nap(1);
    }
    return NULL;
}

static void *high_plain(void *arg) {
    volatile uint32_t *lk = arg;
    struct sched_param p = { .sched_priority = 50 };
    if (syscall(SYS_sched_setscheduler, 0, SCHED_FIFO, &p))
        say("the high thread could not take a real-time standing: errno %d", errno);
    while (!inv_holding)
        sched_yield();
    inv_asked = 1;
    double began = now_us();
    inv_call_left = inv_b;
    int took = plain_take(lk, 3000000);
    inv_latency = now_us() - began;
    inv_asked = 0;    /* the ask is spent; until this moment it survived any re-take */
    if (!took)
        plain_give(lk);
    return NULL;
}

static double inversion_plain(volatile uint32_t *lk) {
    double t0 = now_us();
    *lk = 0;
    inv_latency = 0;
    inv_laps = 0;
    inv_bad = 0;
    inv_holding = 0;
    inv_asked = 0;
    stop = 0;
    pthread_t tb[BUSY], tl, th;
    for (int i = 0; i < BUSY; i++)
        pthread_create(&tb[i], NULL, burner, NULL);
    pthread_create(&tl, NULL, low_plain, (void *)lk);
    pthread_create(&th, NULL, high_plain, (void *)lk);
    pthread_join(th, NULL);
    double took = inv_latency;
    long laps = inv_laps;
    double t1 = now_us();
    stop = 1;
    fx((void *)lk, FUTEX_WAKE, 8, NULL);
    for (int i = 0; i < BUSY; i++)
        pthread_join(tb[i], NULL);
    double t2 = now_us();
    pthread_join(tl, NULL);
    double t3 = now_us();
    printf("cpi:   nothing lent: waited %.0f us, %d bursts to come, the %d busy threads got %ld laps, errno %d (round %.0f ms)\n", took, inv_call_left, BUSY, laps, inv_bad, (t3 - t0) / 1000);
    return took;
}

static double inversion(volatile uint32_t *lk) {
    double t0 = now_us();
    *lk = 0;
    inv_latency = 0;
    inv_laps = 0;
    inv_bad = 0;
    inv_holding = 0;
    inv_asked = 0;
    stop = 0;
    pthread_t tb[BUSY], tl, th;
    for (int i = 0; i < BUSY; i++)
        pthread_create(&tb[i], NULL, burner, NULL);
    pthread_create(&tl, NULL, low_thread, (void *)lk);
    pthread_create(&th, NULL, high_thread, (void *)lk);
    pthread_join(th, NULL);
    double took = inv_latency;
    long laps = inv_laps;
    double t1 = now_us();
    stop = 1;
    fx((void *)lk, FUTEX_WAKE, 8, NULL);
    for (int i = 0; i < BUSY; i++)
        pthread_join(tb[i], NULL);
    double t2 = now_us();
    pthread_join(tl, NULL);
    double t3 = now_us();
    printf("cpi:   held by a low thread, the same %d busy threads: waited %.0f us, %d bursts to come, %ld laps, errno %d (round %.0f ms)\n", BUSY, took, inv_call_left, laps, inv_bad, (t3 - t0) / 1000);
    return took;
}

/* The same, with nothing lent: an ordinary mutex the library waits on by itself,
   which is where an inversion is felt. The two locks version puts a second link
   between the two, and the lent standing has to travel it. */
static struct link {
    volatile uint32_t near;
    volatile uint32_t far;
    volatile int mid_ready;
} chain;

static void *far_low(void *arg) {
    (void)arg;
    setpriority(PRIO_PROCESS, 0, 19);
    for (int i = 0; i < 6 && !stop; i++) {
        if (pi_take(&chain.near, HOLD))
            return NULL;
        for (int b = 0; b < 5; b++) {
            for (int k = 0; k < 6000; k++)
                __asm__ volatile("" ::"r"(k) : "memory");
            sched_yield();
        }
        fx((void *)&chain.near, FUTEX_UNLOCK_PI, 0, NULL);
        nap(2);
    }
    return NULL;
}

/* Holds the second lock, and waits for the first: the link the standing has to
   travel before the low thread, which holds the first, is worth running. */
static void *far_mid(void *arg) {
    (void)arg;
    setpriority(PRIO_PROCESS, 0, 0);
    for (int i = 0; i < 6 && !stop; i++) {
        if (pi_take(&chain.far, HOLD))
            return NULL;
        chain.mid_ready = 1;
        nap(20);
        if (pi_take(&chain.near, HOLD))
            return NULL;
        nap(1);
        fx((void *)&chain.near, FUTEX_UNLOCK_PI, 0, NULL);
        fx((void *)&chain.far, FUTEX_UNLOCK_PI, 0, NULL);
        nap(2);
    }
    return NULL;
}

static void *far_high(void *arg) {
    (void)arg;
    struct sched_param p = { .sched_priority = 50 };
    syscall(SYS_sched_setscheduler, 0, SCHED_FIFO, &p);
    while (!chain.mid_ready && !stop)
        nap(5);
    nap(20);
    double began = now_us();
    int took = pi_take(&chain.far, 3000000);
    inv_latency = now_us() - began;
    if (!took)
        fx((void *)&chain.far, FUTEX_UNLOCK_PI, 0, NULL);
    return NULL;
}

static double chain_probe(void) {
    chain.near = chain.far = 0;
    chain.mid_ready = 0;
    inv_latency = 0;
    inv_bad = 0;
    stop = 0;
    pthread_t tl, tm, th;
    pthread_create(&tl, NULL, far_low, NULL);
    pthread_create(&tm, NULL, far_mid, NULL);
    pthread_create(&th, NULL, far_high, NULL);
    pthread_join(th, NULL);
    double took = inv_latency;
    stop = 1;
    fx((void *)&chain.near, FUTEX_WAKE, 8, NULL);
    fx((void *)&chain.far, FUTEX_WAKE, 8, NULL);
    pthread_join(tm, NULL);
    pthread_join(tl, NULL);
    printf("cpi:   over two locks: waited %.0f us, errno %d\n", took, inv_bad);
    return took;
}

/* ------------------------------------ a standing lent is not the thread's own (1) */

/* H waits for A, held by M; M waits for B, held by L. The standing of H reaches
   L through M: L is lent bump(M's carried), which is bump(bump(H's)). When H gives
   up by time-out M's floor falls back to nothing and M waits with its own
   standing; L must fall back with it, to bump(M's own), not stay lent the
   standing H once lent. Watched through the serving order of B: W, a thread ranked
   between the two (real-time 40), arrives after H has gone, and the give-back of B
   goes to the better-ranked waiter: W, and not M. */
static volatile int f1_served;
static volatile int f1_m_ready;
static volatile uint32_t f1_ab[2];   /* f1_ab[0] = A, f1_ab[1] = B */
struct f1_role {
    int rt;
    int seq;
    int answered;
};

static void *f1_mid(void *arg) {
    struct f1_role *c = arg;
    /* M: holds A and waits for B. */
    long r = fx((void *)&f1_ab[0], FUTEX_LOCK_PI, 0, NULL);
    if (r) {
        c->answered = errno;
        return NULL;
    }
    f1_m_ready = 1;
    /* wait until H is waiting behind A: its standing is what M is lent by then */
    while ((f1_ab[0] & WAITERS) == 0)
        nap(1);
    nap(50);
    errno = 0;
    r = fx((void *)&f1_ab[1], FUTEX_LOCK_PI, 0, NULL);
    c->answered = r < 0 ? errno : 0;
    if (r == 0) {
        c->seq = ++f1_served;
        fx((void *)&f1_ab[1], FUTEX_UNLOCK_PI, 0, NULL);
        fx((void *)&f1_ab[0], FUTEX_UNLOCK_PI, 0, NULL);
    }
    return NULL;
}

/* H: the real-time thread that waits for A (held by M) with a time on it. */
static volatile int f1_h_answered;

static void *f1_high(void *arg) {
    (void)arg;
    struct sched_param p = { .sched_priority = 50 };
    if (syscall(SYS_sched_setscheduler, 0, SCHED_FIFO, &p))
        say("f1: the high waiter could not take a real-time standing: errno %d", errno);
    struct timespec at;
    clock_gettime(CLOCK_REALTIME, &at);
    at.tv_nsec += 150000000;
    if (at.tv_nsec >= 1000000000) { at.tv_sec++; at.tv_nsec -= 1000000000; }
    errno = 0;
    long r = fx((void *)&f1_ab[0], FUTEX_LOCK_PI, 0, &at);
    f1_h_answered = (int)(r < 0 ? errno : 0);
    if (r == 0) {
        fx((void *)&f1_ab[0], FUTEX_UNLOCK_PI, 0, NULL);
    }
    return NULL;
}

/* W: the late waiter, real-time 40, ranked between M's own standing (100) and
   the 1051 that H lent. */
static void *f1_late(void *arg) {
    struct f1_role *c = arg;
    struct sched_param p = { .sched_priority = c->rt };
    if (syscall(SYS_sched_setscheduler, 0, SCHED_FIFO, &p))
        say("f1: the late waiter could not take a real-time standing: errno %d", errno);
    errno = 0;
    long r = fx((void *)&f1_ab[1], FUTEX_LOCK_PI, 0, NULL);
    c->answered = r < 0 ? errno : 0;
    if (r == 0) {
        c->seq = ++f1_served;
        fx((void *)&f1_ab[1], FUTEX_UNLOCK_PI, 0, NULL);
    }
    return NULL;
}

/* Fault 1: what a thread is lent is not its own. H waits for A, held by M; M waits
   for B, held by L. The standing of H reaches L through M: L is lent bump(M's
   carried), which is bump(bump(H's)). When H gives up by time-out M's floor falls
   back to nothing and M waits with its own standing; L must fall back with it, to
   bump(M's own), not stay lent the standing H once lent. Watched through the
   serving order of B: W, a thread ranked between the two (real-time 40), arrives
   after H has gone, and the give-back of B goes to the better-ranked waiter: W,
   and not M. */
static void f1_probe(void) {
    static struct f1_role mrole, wrole;
    f1_ab[0] = f1_ab[1] = 0;
    f1_served = 0;
    f1_m_ready = 0;
    f1_h_answered = -1;
    memset(&mrole, 0, sizeof mrole);
    memset(&wrole, 0, sizeof wrole);
    wrole.rt = 40;
    /* L, the low holder of B, is this thread: nice 19. */
    setpriority(PRIO_PROCESS, 0, 19);
    long r = fx((void *)&f1_ab[1], FUTEX_LOCK_PI, 0, NULL);
    check(r == 0, "f1: the low thread holds B");
    pthread_t tm, tw, th;
    pthread_create(&tm, NULL, f1_mid, &mrole);
    while (!f1_m_ready)
        nap(1);
    nap(60);   /* M is on its way into B and queued behind it */
    /* H takes a real-time standing and waits for A, held by M: H's standing is
       1050, lent to M (1051) and through M to L (1052). */
    pthread_create(&th, NULL, f1_high, NULL);
    while (f1_h_answered < 0)
        nap(5);
    say("f1: H waiting for A (held by M, who waits for B held by L) -> errno %d", f1_h_answered);
    check(f1_h_answered == ETIMEDOUT, "f1: H gives up by time-out");
    /* W arrives now, real-time 40: ranked between M's own standing (100) and the
       1051 H lent. */
    pthread_create(&tw, NULL, f1_late, &wrole);
    nap(250);
    /* The give-back of B goes to the best-ranked waiter, which must be W. */
    fx((void *)&f1_ab[1], FUTEX_UNLOCK_PI, 0, NULL);
    pthread_join(tw, NULL);
    pthread_join(tm, NULL);
    pthread_join(th, NULL);
    say("f1: W (rt 40) was served at %d, M (nice 0) at %d; answered %d, %d", wrole.seq, mrole.seq, wrole.answered, mrole.answered);
    check(wrole.seq == 1 && mrole.seq == 2,
          "f1: once H has given up, L is lent only M's own standing: W (rt 40) is served before M, not after");
    setpriority(PRIO_PROCESS, 0, 0);
}

/* ---------------------------------------------------------------- the fair share (2) */

/* Fault 2: while a lock is lent something, the pick must not order every thread
   on the machine by rank. A crowd of threads at nice 0 and one at nice 5 share
   the cores: nothing is lent and each gets its turns in the round queue. While a
   lock elsewhere on the machine is lent something for a whole second the nice-5
   thread must keep the same share of the laps within 20%: the boost takes only
   the lent thread ahead of the queue, and the queue itself is the round it
   always was. */
#define SHARE_N 9   /* eight at nice 0 and one at nice 5: more threads than cores */
static volatile int share_stop;
static volatile long share_laps[SHARE_N];

static void *share_runner(void *arg) {
    int k = (int)(long)arg;
    if (k == SHARE_N - 1)
        setpriority(PRIO_PROCESS, 0, 5);
    while (!share_stop) {
        for (int i = 0; i < 3000; i++)
            __asm__ volatile("" ::"r"(i) : "memory");
        share_laps[k]++;
        sched_yield();
    }
    return NULL;
}

/* The crowd for a stretch of wall time: the laps of the nice-5 thread as a
   fraction of the mean laps of the eight nice-0 threads. */
static double share_of(double us) {
    share_stop = 0;
    for (int i = 0; i < SHARE_N; i++)
        share_laps[i] = 0;
    pthread_t t[SHARE_N];
    for (int i = 0; i < SHARE_N; i++)
        pthread_create(&t[i], NULL, share_runner, (void *)(long)i);
    double began = now_us();
    while (now_us() - began < us)
        nap(5);
    share_stop = 1;
    for (int i = 0; i < SHARE_N; i++)
        pthread_join(t[i], NULL);
    long sum = 0;
    for (int i = 0; i < SHARE_N - 1; i++)
        sum += share_laps[i];
    double mean = (double)sum / (SHARE_N - 1);
    say("share: laps %ld %ld %ld %ld %ld %ld %ld %ld, nice 5 %ld", share_laps[0], share_laps[1], share_laps[2], share_laps[3], share_laps[4], share_laps[5], share_laps[6], share_laps[7], share_laps[8]);
    if (mean <= 0)
        return 0;
    return (double)share_laps[SHARE_N - 1] / mean;
}

/* A lock lent something for a whole second: H waits on A, held by M (nice 0), who
   waits on B held by L (nice 19). While H waits, both are lent something. */
static volatile uint32_t share_a, share_b;
static volatile int share_go, share_release;

static void *share_m(void *arg) {
    (void)arg;
    setpriority(PRIO_PROCESS, 0, 0);
    if (fx((void *)&share_a, FUTEX_LOCK_PI, 0, NULL))
        return NULL;
    fx((void *)&share_b, FUTEX_LOCK_PI, 0, NULL);
    fx((void *)&share_a, FUTEX_UNLOCK_PI, 0, NULL);
    fx((void *)&share_b, FUTEX_UNLOCK_PI, 0, NULL);
    return NULL;
}

static void *share_l(void *arg) {
    (void)arg;
    setpriority(PRIO_PROCESS, 0, 19);
    if (fx((void *)&share_b, FUTEX_LOCK_PI, 0, NULL))
        return NULL;
    share_go = 1;
    /* held for the whole second: asleep until the main thread says go on */
    while (!share_release)
        fx((void *)&share_release, FUTEX_WAIT, 0, NULL);
    fx((void *)&share_b, FUTEX_UNLOCK_PI, 0, NULL);
    return NULL;
}

static void *share_h(void *arg) {
    (void)arg;
    struct sched_param p = { .sched_priority = 50 };
    if (syscall(SYS_sched_setscheduler, 0, SCHED_FIFO, &p))
        return NULL;
    struct timespec ts;
    clock_gettime(CLOCK_REALTIME, &ts);
    ts.tv_sec += 3;   /* longer than the stretch measured, then it gives up */
    fx((void *)&share_a, FUTEX_LOCK_PI, 0, &ts);
    return NULL;
}

static void share_probe(void) {
    /* The share with nothing lent, first. */
    double plain = share_of(800000);
    say("share: without anything lent, the nice-5 thread got %.2f of the nice-0 threads' mean laps", plain);
    check(plain > 0.2, "share: the crowd gets its turns when nothing is lent");
    /* Now the same crowd, for a whole second, while a lock elsewhere is lent
       something: H waits on A, held by M, who waits on B held by L. */
    share_a = share_b = 0;
    share_go = share_release = 0;
    pthread_t tl, tm, th;
    pthread_create(&tl, NULL, share_l, NULL);
    while (!share_go)
        nap(1);
    pthread_create(&tm, NULL, share_m, NULL);
    nap(100);
    pthread_create(&th, NULL, share_h, NULL);
    nap(200);   /* H's wait is under way: the lock is lent */
    double lent = share_of(1000000);
    double diff = lent > plain ? (lent - plain) / plain : (plain - lent) / plain;
    say("share: with a lock lent something for a second: %.2f, difference %.1f%% (allowed 20%%)", lent, diff * 100);
    share_release = 1;
    fx((void *)&share_release, FUTEX_WAKE, 8, NULL);
    pthread_join(th, NULL);
    pthread_join(tm, NULL);
    pthread_join(tl, NULL);
    check(diff <= 0.20, "while a lock is lent something, a thread at nice 5 beside threads at nice 0 keeps its share within 20%");
}

/* ------------------------------------------ a lock held by a thread of another program (3) */

/* A thread of another program holds a shared priority-inheriting lock and then dies.
   The waiter of this program must be given the lock, marked with the death: the
   table is one for the whole machine and keeps its floors by thread number, so it
   does not matter whose thread the owner is. */
static void cross_probe(void) {
    volatile uint32_t *sh = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    sh[0] = 0;
    sh[1] = 0;
    pid_t p = fork();
    if (p == 0) {
        long r = fx((void *)&sh[0], FUTEX_LOCK_PI, 0, NULL);
        sh[1] = r == 0 ? 1 : 2;
        nap(200);
        _exit(0);   /* dies holding it, on nobody's robust list */
    }
    while (sh[1] == 0)
        nap(1);
    check(sh[1] == 1 && (sh[0] & TID) != 0 && (sh[0] & TID) != (uint32_t)syscall(SYS_gettid), "a shared PI lock is held by a thread of another program");
    struct timespec at;
    clock_gettime(CLOCK_REALTIME, &at);
    at.tv_sec += 3;
    errno = 0;
    long r = fx((void *)&sh[0], FUTEX_LOCK_PI, 0, &at);
    int status;
    waitpid(p, &status, 0);
    say("a lock held by a thread of another program that ended: %ld errno %d, the word is %#x", r, r < 0 ? errno : 0, sh[0]);
    check(r == 0 && (sh[0] & TID) == (uint32_t)syscall(SYS_gettid), "the waiter is given the lock its holder in another program left");
    check((sh[0] & DIED) != 0, "and finds the mark of the death in the word");
    fx((void *)&sh[0], FUTEX_UNLOCK_PI, 0, NULL);
    munmap((void *)sh, 4096);
}

/* ------------------------------------- the table keeps only what is waited for (4) */

/* A lock taken and given back through the kernel with nobody waiting on it leaves
   nothing in the table: the program then takes the word the way a library does
   first, by compare-and-swap, and a waiter that comes after must be served rather
   than refused for a record that no longer agrees with the word. */
static volatile uint32_t stale_lk;
static volatile int stale_ready;
static volatile int stale_state;
static volatile int stale_done;

static void *stale_first(void *arg) {
    (void)arg;
    /* waits on the lock this thread took through the kernel, and gives it back
       in the program's own words once it has it: a swap of its number for zero. */
    fx((void *)&stale_lk, FUTEX_LOCK_PI, 0, NULL);
    uint32_t mine = (uint32_t)syscall(SYS_gettid);
    __sync_bool_compare_and_swap(&stale_lk, mine, 0);
    stale_ready = 1;
    return NULL;
}

static void *stale_waiter(void *arg) {
    (void)arg;
    struct timespec at;
    clock_gettime(CLOCK_REALTIME, &at);
    at.tv_sec += 2;
    errno = 0;
    long r = fx((void *)&stale_lk, FUTEX_LOCK_PI, 0, &at);
    stale_state = r < 0 ? errno : 0;
    if (r == 0)
        fx((void *)&stale_lk, FUTEX_UNLOCK_PI, 0, NULL);
    stale_done = 1;
    return NULL;
}

static void stale_probe(void) {
    stale_lk = 0;
    stale_ready = 0;
    stale_done = 0;
    stale_state = -1;
    /* A take and a give-back through the kernel, contended once: the table
       learns of the lock and then hears nothing more of it. */
    long r = fx((void *)&stale_lk, FUTEX_LOCK_PI, 0, NULL);
    pthread_t t;
    pthread_create(&t, NULL, stale_first, NULL);
    nap(100);
    fx((void *)&stale_lk, FUTEX_UNLOCK_PI, 0, NULL);
    pthread_join(t, NULL);
    say("kernel take + contended give-back, then the word given back in the program's own words: %#x", stale_lk);
    check(stale_ready == 1 && stale_lk == 0, "after a contended take and give-back the word is clean");
    /* Now the word is taken by compare-and-swap alone, as a library does first. */
    uint32_t mine = (uint32_t)syscall(SYS_gettid);
    int won = __sync_bool_compare_and_swap(&stale_lk, 0, mine);
    check(won == 1, "the program can take the word itself when nothing waits for it");
    /* And a waiter behind it is served through the kernel: the table's record of
       the lock it kept before does not stand in the way of the word's owner. */
    pthread_create(&t, NULL, stale_waiter, NULL);
    nap(400);
    fx((void *)&stale_lk, FUTEX_UNLOCK_PI, 0, NULL);
    pthread_join(t, NULL);
    say("and the waiter behind that take answered %d", stale_state);
    check(stale_done == 1 && stale_state == 0, "a waiter behind a take the program made itself is served, not refused for a stale record");
}

/* ---------------------------------------- a lock held over an execve (11) */

/* A thread that calls execve loses its memory but keeps its number; its siblings
   end. A sibling held a shared priority-inheriting lock, and one was waiting on
   another: when the execve goes through, what the siblings held is settled the
   way it is in exit_thread, and the waiter here is given the lock with the mark
   of the death. */
static volatile int ex_held;

/* sh[0] is the lock it holds; sh[2] is a lock nobody is going to give back, so the
   holder sits in a wait of its own that the execve has to settle too. */
static void *ex_holder(void *arg) {
    volatile uint32_t *sh = arg;
    long r = fx((void *)&sh[0], FUTEX_LOCK_PI, 0, NULL);
    ex_held = r == 0 ? 1 : 2;
    if (r == 0)
        fx((void *)&sh[2], FUTEX_LOCK_PI, 0, NULL);   /* held by the waiter's program: this blocks */
    return NULL;
}

static void exec_probe(void) {
    volatile uint32_t *sh = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    for (int i = 0; i < 4; i++)
        sh[i] = 0;
    ex_held = 0;
    pid_t p = fork();
    if (p == 0) {
        pthread_t th;
        /* the leader of this program holds sh[2], so the sibling that holds sh[0]
           is made to wait on it: a wait of its own for the execve to settle */
        fx((void *)&sh[2], FUTEX_LOCK_PI, 0, NULL);
        pthread_create(&th, NULL, ex_holder, (void *)sh);
        while (ex_held == 0)
            nap(1);
        if (ex_held != 1)
            _exit(3);
        /* the waiter here has put its mark in the word and is parked on it */
        for (int k = 0; k < 2000 && (sh[0] & WAITERS) == 0; k++)
            nap(1);
        if ((sh[0] & WAITERS) == 0)
            _exit(5);   /* nobody came to wait: nothing to settle */
        nap(20);
        /* a mode that keeps the new program alive a while: the lock is settled by the
           execve itself, not by the end of what it became */
        execl("/Applications/cpi.app", "cpi", "nap", (char *)NULL);
        _exit(4);   /* the execve did not go through */
    }
    while ((sh[0] & TID) == 0)
        nap(1);
    check((sh[0] & TID) != 0 && (sh[0] & TID) != (uint32_t)syscall(SYS_gettid), "a thread of another program holds a shared PI lock");
    struct timespec at;
    clock_gettime(CLOCK_REALTIME, &at);
    at.tv_sec += 3;
    errno = 0;
    long r = fx((void *)&sh[0], FUTEX_LOCK_PI, 0, &at);
    int status;
    waitpid(p, &status, 0);
    say("a lock held by a sibling over an execve: %ld errno %d, the word is %#x, the program that ran execl ended %s %d",
        r, r < 0 ? errno : 0, sh[0], WIFEXITED(status) ? "with" : "by signal", WIFEXITED(status) ? WEXITSTATUS(status) : WTERMSIG(status));
    check(WIFEXITED(status) && WEXITSTATUS(status) == 0, "the execve went through");
    check(r == 0 && (sh[0] & TID) == (uint32_t)syscall(SYS_gettid), "the waiter is given the lock the sibling held over the execve");
    check((sh[0] & DIED) != 0, "and finds the mark of the death in the word");
    fx((void *)&sh[0], FUTEX_UNLOCK_PI, 0, NULL);
    munmap((void *)sh, 4096);
}


/* ------------------------------------- 200 waiters behind one lock (9) */

/* What one contend costs with two hundred threads waiting on the lock: the
   whole serving of the queue divided by the number of waiters. The table keeps
   its waiters in rank order, so each contend is an insert and each hand-over a
   step, not a walk of the tree behind the lock. */
#define CONTEND_N 200
static volatile uint32_t contend_lk;
static volatile int contend_ready;
static volatile double contend_span;

static void *contend_wait(void *arg) {
    (void)arg;
    __sync_fetch_and_add(&contend_ready, 1);
    fx((void *)&contend_lk, FUTEX_LOCK_PI, 0, NULL);
    fx((void *)&contend_lk, FUTEX_UNLOCK_PI, 0, NULL);
    return NULL;
}

static void contend_probe(void) {
    pthread_t th[CONTEND_N];
    contend_lk = 0;
    contend_ready = 0;
    long r = fx((void *)&contend_lk, FUTEX_LOCK_PI, 0, NULL);
    check(r == 0, "the owner takes the lock");
    int made = 0;
    for (long i = 0; i < CONTEND_N; i++)
        if (pthread_create(&th[i], NULL, contend_wait, NULL) == 0)
            made++;
        else
            break;
    while (contend_ready < made)
        nap(1);
    nap(500);   /* and all of them parked behind the lock */
    double t0 = now_us();
    fx((void *)&contend_lk, FUTEX_UNLOCK_PI, 0, NULL);
    for (int i = 0; i < made; i++)
        pthread_join(th[i], NULL);
    double t1 = now_us();
    contend_span = t1 - t0;
    say("%d threads waiting on the lock: one contend %.0f us (all served in %.0f us)", made, contend_span / made, contend_span);
    check(made == CONTEND_N && contend_span / made < 20000, "one contend with 200 threads waiting on the lock stays cheap");
}

/* The holder lets go in its own words at the moment the kernel puts the other
   thread to sleep. Once a lap the asker asks the kernel for a lock that is held,
   and the holder lets go a little later. How much later follows the last lap: it
   grows while the word had no waiters bit yet and shrinks once it had, so every
   lap lands close to the moment the kernel marks the word. A sleeper that is lost
   there is lost for good: there is no third thread to wake it. */
#define RACE_LAPS 20000
static volatile uint32_t race_lk;
static volatile int race_held, race_asks, race_got;
static volatile long race_plain, race_marked;

static void race_until(volatile int *at, int lap) {
    for (int turn = 0; *at != lap; turn++)
        if (turn > 20000)
            sched_yield();
}

static void *race_holder(void *arg) {
    uint32_t tid = (uint32_t)syscall(SYS_gettid), seed = 12345;
    int wait = 100;
    (void)arg;
    for (int lap = 1; lap <= RACE_LAPS; lap++) {
        while (!__sync_bool_compare_and_swap(&race_lk, 0, tid))
            ;
        race_held = lap;
        race_until(&race_asks, lap);
        seed = seed * 1103515245u + 12345u;
        for (volatile int k = wait + (int)((seed >> 16) % 64); k > 0; k--)
            ;
        if (__sync_bool_compare_and_swap(&race_lk, tid, 0)) {
            race_plain = race_plain + 1;
            wait += 8;
        } else {
            fx((void *)&race_lk, FUTEX_UNLOCK_PI, 0, NULL);
            race_marked = race_marked + 1;
            wait -= wait >= 8 ? 8 : 0;
        }
        race_until(&race_got, lap);
    }
    return NULL;
}

static void *race_asker(void *arg) {
    uint32_t tid = (uint32_t)syscall(SYS_gettid);
    (void)arg;
    for (int lap = 1; lap <= RACE_LAPS; lap++) {
        race_until(&race_held, lap);
        race_asks = lap;
        while (fx((void *)&race_lk, FUTEX_LOCK_PI, 0, NULL) != 0)
            ;
        if (!__sync_bool_compare_and_swap(&race_lk, tid, 0))
            fx((void *)&race_lk, FUTEX_UNLOCK_PI, 0, NULL);
        race_got = lap;
    }
    return NULL;
}

static void race_probe(void) {
    pthread_t th[2];
    if (pthread_create(&th[0], NULL, race_holder, NULL) != 0 || pthread_create(&th[1], NULL, race_asker, NULL) != 0) {
        check(0, "two threads start");
        return;
    }
    int was = -1, still = 0;
    while (race_got < RACE_LAPS && still < 50) {
        nap(100);
        still = race_got == was ? still + 1 : 0;
        was = race_got;
    }
    say("%d of %d laps, let go before the mark %ld times and after it %ld times, the word is %#x", race_got, RACE_LAPS, race_plain, race_marked, race_lk);
    check(still < 50, "no thread sleeps on a lock that its holder let go");
    if (still >= 50) {
        printf("cpi: %d failed\n", failures);
        exit(1);
    }
    check(race_plain > RACE_LAPS / 20 && race_marked > RACE_LAPS / 20, "and the laps fell on both sides of the mark");
    for (int i = 0; i < 2; i++)
        pthread_join(th[i], NULL);
}

int main(int argc, char **argv) {
    setvbuf(stdout, NULL, _IONBF, 0);
    const char *mode = argc > 1 ? argv[1] : "all";
    int all = !strcmp(mode, "all");
    if (all || !strcmp(mode, "calls")) {
        attribute_probe();
        raw_probe();
    }
    if (all || !strcmp(mode, "wait")) {
        timeout_probe();
        trylock_probe();
        order_probe();
        signal_probe();
    }
    if (all || !strcmp(mode, "dead")) {
        dead_probe();
        marked_probe();
        robust_list_probe();
        grave_probe();
        handover_probe();
    }
    if (all || !strcmp(mode, "shared")) {
        shared_probe();
        ring_probe();
    }
    if (all || !strcmp(mode, "cost")) {
        cost_probe();
    }
    if (all || !strcmp(mode, "f1")) {
        f1_probe();
    }
    if (all || !strcmp(mode, "share")) {
        share_probe();
    }
    if (all || !strcmp(mode, "cross")) {
        cross_probe();
    }
    if (all || !strcmp(mode, "stale")) {
        stale_probe();
    }
    if (all || !strcmp(mode, "exec")) {
        exec_probe();
    }
    if (all || !strcmp(mode, "contend")) {
        contend_probe();
    }
    if (all || !strcmp(mode, "race")) {
        race_probe();
    }
    if (!strcmp(mode, "nap")) {
        nap(5000);   /* the program an execve became: alive while the other side looks */
    }
    if (!strcmp(mode, "inversion")) {
        static volatile uint32_t one;
        double plain[ROUNDS], lent[ROUNDS];
        int errs = 0;
        /* The two shapes run in turn, not five of one after five of the other: a change of load on
           the machine between the blocks used to fall on one side only and cut the ratio under its
           limit while every errno was zero. Alternating, each side meets the same load. */
        for (int r = 0; r < ROUNDS; r++) {
            say("inversion: round %d, ordinary", r + 1);
            plain[r] = inversion_plain(&one);
            errs |= inv_bad;
            say("inversion: round %d, lending", r + 1);
            lent[r] = inversion(&one);
            errs |= inv_bad;
            nap(200);
        }
        /* medians */
        for (int i = 0; i < ROUNDS; i++)
            for (int j = i + 1; j < ROUNDS; j++) {
                if (plain[j] < plain[i]) { double t = plain[i]; plain[i] = plain[j]; plain[j] = t; }
                if (lent[j] < lent[i]) { double t = lent[i]; lent[i] = lent[j]; lent[j] = t; }
            }
        double pm = plain[ROUNDS / 2], lm = lent[ROUNDS / 2];
        say("median of %d rounds: ordinary mutex %.0f us, lending mutex %.0f us (%.1fx)", ROUNDS, pm, lm, lm > 0 ? pm / lm : 0);
        check(errs == 0, "the good thread was answered every round, with no error");
        check(pm > 0 && lm > 0 && lm * 2 <= pm, "the lending lock is at least twice as fast as the ordinary one with twelve busy threads");
        double chained = chain_probe();
        check(chained > 0 && chained < 1500000 && inv_bad == 0, "and it travels a chain of two locks");
    }
    if (failures) {
        printf("cpi: %d failed\n", failures);
        return 1;
    }
    printf("cpi: all ok\n");
    return 0;
}
