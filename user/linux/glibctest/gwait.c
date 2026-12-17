/* Timed waits: each one is asked to wait 100 ms and the time it really takes is
   measured. A wait that comes back at once (a futex with a bad absolute time, a
   condvar on the wrong clock, a timerfd or an eventfd in epoll_wait, ppoll)
   would spin a caller that loops on it. Prints one line per wait and ends with
   "gwait: all ok" or "gwait: N failed". */
#define _GNU_SOURCE
#include <errno.h>
#include <linux/futex.h>
#include <poll.h>
#include <pthread.h>
#include <semaphore.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/eventfd.h>
#include <sys/select.h>
#include <sys/syscall.h>
#include <sys/time.h>
#include <sys/timerfd.h>
#include <time.h>
#include <unistd.h>

#define WANT 100 /* ms */

static int failed;
static int total;

static long mono_ns(void)
{
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec * 1000000000L + t.tv_nsec;
}

static long real_ns(void)
{
    struct timespec t;
    clock_gettime(CLOCK_REALTIME, &t);
    return t.tv_sec * 1000000000L + t.tv_nsec;
}

static void report(const char *name, long ns)
{
    long ms = ns / 1000000L;
    int ok = ms >= WANT - 2; /* the clock and the call itself are not free */
    total++;
    if (!ok)
        failed++;
    printf("gwait: %-26s want %d ms, took %ld ms %s\n", name, WANT, ms, ok ? "ok" : "EARLY");
    fflush(stdout);
}

static struct timespec rel(int ms)
{
    struct timespec t = { ms / 1000, (long)(ms % 1000) * 1000000L };
    return t;
}

static void cond_wait_clock(const char *name, clock_t clk)
{
    pthread_condattr_t a;
    pthread_cond_t c;
    pthread_mutex_t m = PTHREAD_MUTEX_INITIALIZER;
    pthread_condattr_init(&a);
    pthread_condattr_setclock(&a, clk);
    pthread_cond_init(&c, &a);
    struct timespec abs;
    long base = clk == CLOCK_MONOTONIC ? mono_ns() : real_ns();
    long ns = base + (long)WANT * 1000000L;
    abs.tv_sec = ns / 1000000000L;
    abs.tv_nsec = ns % 1000000000L;
    pthread_mutex_lock(&m);
    long t0 = mono_ns();
    int r = pthread_cond_timedwait(&c, &m, &abs);
    long t1 = mono_ns();
    pthread_mutex_unlock(&m);
    if (r != ETIMEDOUT) {
        printf("gwait: %s returned %d not ETIMEDOUT\n", name, r);
        failed++;
    }
    report(name, t1 - t0);
    pthread_cond_destroy(&c);
    pthread_condattr_destroy(&a);
}

static void cond_clockwait(const char *name, clockid_t clk)
{
    pthread_cond_t c = PTHREAD_COND_INITIALIZER;
    pthread_mutex_t m = PTHREAD_MUTEX_INITIALIZER;
    struct timespec abs;
    long ns = (clk == CLOCK_MONOTONIC ? mono_ns() : real_ns()) + (long)WANT * 1000000L;
    abs.tv_sec = ns / 1000000000L;
    abs.tv_nsec = ns % 1000000000L;
    pthread_mutex_lock(&m);
    long t0 = mono_ns();
    int r = pthread_cond_clockwait(&c, &m, clk, &abs);
    long t1 = mono_ns();
    pthread_mutex_unlock(&m);
    if (r != ETIMEDOUT) {
        printf("gwait: %s returned %d not ETIMEDOUT\n", name, r);
        failed++;
    }
    report(name, t1 - t0);
    pthread_cond_destroy(&c);
}

static void futex_wait(const char *name, int op, struct timespec *ts, int *u)
{
    long t0 = mono_ns();
    /* u must equal the expected word (1): a mismatch is EAGAIN at once */
    int r = syscall(SYS_futex, u, op, 1, ts, NULL, FUTEX_BITSET_MATCH_ANY);
    long t1 = mono_ns();
    if (r != -1 || errno != ETIMEDOUT) {
        printf("gwait: %s returned %d errno %d not ETIMEDOUT\n", name, r, errno);
        failed++;
    }
    report(name, t1 - t0);
}

int main(void)
{
    cond_wait_clock("cond_timedwait_mono", CLOCK_MONOTONIC);
    cond_wait_clock("cond_timedwait_real", CLOCK_REALTIME);
    cond_clockwait("cond_clockwait_mono", CLOCK_MONOTONIC);
    cond_clockwait("cond_clockwait_real", CLOCK_REALTIME);

    {
        /* pthread_mutex_timedlock on a mutex another thread holds: it has to
           time out on CLOCK_REALTIME after 100 ms. */
        pthread_mutex_t m = PTHREAD_MUTEX_INITIALIZER;
        pthread_mutex_lock(&m);
        long ns = real_ns() + (long)WANT * 1000000L;
        struct timespec abs = { ns / 1000000000L, ns % 1000000000L };
        long t0 = mono_ns();
        int r = pthread_mutex_timedlock(&m, &abs);
        long t1 = mono_ns();
        if (r != ETIMEDOUT) {
            printf("gwait: pthread_mutex_timedlock returned %d not ETIMEDOUT\n", r);
            failed++;
        }
        report("pthread_mutex_timedlock", t1 - t0);
        pthread_mutex_unlock(&m);
    }

    {
        int u = 1;
        struct timespec ts = rel(WANT);
        futex_wait("futex_wait_rel", FUTEX_WAIT, &ts, &u);
        long ns = mono_ns() + (long)WANT * 1000000L;
        ts.tv_sec = ns / 1000000000L;
        ts.tv_nsec = ns % 1000000000L;
        futex_wait("futex_wait_bitset_mono", FUTEX_WAIT_BITSET, &ts, &u);
        ns = real_ns() + (long)WANT * 1000000L;
        ts.tv_sec = ns / 1000000000L;
        ts.tv_nsec = ns % 1000000000L;
        futex_wait("futex_wait_bitset_real", FUTEX_WAIT_BITSET | FUTEX_CLOCK_REALTIME, &ts, &u);
    }

    {
        struct timespec ts = rel(WANT);
        long t0 = mono_ns();
        nanosleep(&ts, NULL);
        report("nanosleep", mono_ns() - t0);

        ts = rel(WANT);
        t0 = mono_ns();
        clock_nanosleep(CLOCK_MONOTONIC, 0, &ts, NULL);
        report("clock_nanosleep_rel", mono_ns() - t0);

        long ns = mono_ns() + (long)WANT * 1000000L;
        ts.tv_sec = ns / 1000000000L;
        ts.tv_nsec = ns % 1000000000L;
        t0 = mono_ns();
        clock_nanosleep(CLOCK_MONOTONIC, TIMER_ABSTIME, &ts, NULL);
        report("clock_nanosleep_abs", mono_ns() - t0);
    }

    {
        struct pollfd p = { -1, 0, 0 };
        struct timespec ts = rel(WANT);
        long t0 = mono_ns();
        int r = ppoll(&p, 0, &ts, NULL);
        report("ppoll_timeout", mono_ns() - t0);
        if (r != 0) {
            printf("gwait: ppoll returned %d\n", r);
            failed++;
        }

        t0 = mono_ns();
        poll(NULL, 0, WANT);
        report("poll_timeout", mono_ns() - t0);

        struct timeval tv = { 0, WANT * 1000 };
        t0 = mono_ns();
        select(0, NULL, NULL, NULL, &tv);
        report("select_timeout", mono_ns() - t0);
    }

    {
        int ep = epoll_create1(0);
        struct epoll_event ev;
        long t0 = mono_ns();
        epoll_wait(ep, &ev, 1, WANT);
        report("epoll_wait_timeout", mono_ns() - t0);

        int efd = eventfd(0, EFD_CLOEXEC | EFD_NONBLOCK);
        ev.events = EPOLLIN;
        ev.data.u64 = 0xefd;
        epoll_ctl(ep, EPOLL_CTL_ADD, efd, &ev);
        t0 = mono_ns();
        epoll_wait(ep, &ev, 1, WANT);
        report("epoll_wait_eventfd", mono_ns() - t0);
        epoll_ctl(ep, EPOLL_CTL_DEL, efd, NULL);
        close(efd);

        int tfd = timerfd_create(CLOCK_MONOTONIC, TFD_CLOEXEC | TFD_NONBLOCK);
        struct itimerspec its;
        memset(&its, 0, sizeof its);
        its.it_value = rel(WANT);
        timerfd_settime(tfd, 0, &its, NULL);
        ev.events = EPOLLIN;
        ev.data.u64 = 0x7fd;
        epoll_ctl(ep, EPOLL_CTL_ADD, tfd, &ev);
        t0 = mono_ns();
        int r = epoll_wait(ep, &ev, 1, -1);
        struct timespec before = { 0, 0 }, after = { 0, 0 };
        clock_gettime(CLOCK_MONOTONIC, &before);
        uint64_t ticks;
        if (r == 1)
            read(tfd, &ticks, sizeof ticks);
        clock_gettime(CLOCK_MONOTONIC, &after);
        (void)before;
        (void)after;
        report("epoll_wait_timerfd", mono_ns() - t0);
        epoll_ctl(ep, EPOLL_CTL_DEL, tfd, NULL);
        close(tfd);
        close(ep);
    }

    {
        sem_t s;
        sem_init(&s, 0, 0);
        long ns = real_ns() + (long)WANT * 1000000L;
        struct timespec abs = { ns / 1000000000L, ns % 1000000000L };
        long t0 = mono_ns();
        int r = sem_timedwait(&s, &abs);
        report("sem_timedwait", mono_ns() - t0);
        if (r != -1 || errno != ETIMEDOUT) {
            printf("gwait: sem_timedwait returned %d errno %d\n", r, errno);
            failed++;
        }
        sem_destroy(&s);
    }

    printf("gwait: %d of %d waits took their time, %d failed\n", total - failed, total, failed);
    if (failed)
        printf("gwait: %d failed\n", failed);
    else
        printf("gwait: all ok\n");
    return failed ? 1 : 0;
}
