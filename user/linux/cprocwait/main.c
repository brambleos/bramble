/* Does a program opened *from the desktop* still give the core back when it waits?
   Built by `make test-procwait BOARD=wyse` and packed with a manifest that has `window`, so the
   window server starts it as a `Proc` (src/shell/proc.rs) and not as a child of the shell
   (src/shell/group.rs). The two paths used to differ in one mark on the file table, `group`, and
   without it `epoll_wait` and `pselect6` with nothing ready waited inside the call, on the core
   that draws the desktop, and the desktop stood still while an idle program spun. A program that
   opens a window asks for things and gets into this code by accident; a browser talks Wayland and
   sits in `epoll_wait` for a living, which is how the fault was first seen.

   Each case prints one line, `procwait: NAME ok` or `procwait: NAME WRONG ...`, and the driver
   (scripts/wyse-procwait-test.py) watches the serial and the screen while they run.

     a      epoll_wait with no end, an eventfd written by a second thread after 3 s: returns 1
     hold   the same wait again, 90 s of nothing ready, so the driver has a window in which to
          check that the desktop still ticks. Named apart because it tests nothing of its own.
     b      epoll_wait for 500 ms with nothing ready: 0, and it lasted about 500 ms
     c      two threads at once in epoll_wait, 4 s and 1 s: each ends at its own time
     d      the same two with ppoll, and the same two with pselect
     e      SIGUSR1 with a handler and no SA_RESTART during epoll_wait with no end: EINTR; the
            next epoll_wait for 500 ms must last about 500 ms, so the old deadline went with it
     f      a forked child in epoll_wait for 1 s, the parent waiting for it: the child's own
            table has the mark too

   Everything is measured against CLOCK_MONOTONIC in the thread that waits, and the bounds are wide
   on purpose: this runs under TCG. A wait that never ends would hang the test, so the driver also
   has a deadline of its own and reports the run as failed if a line is missing. */
#define _GNU_SOURCE
#include <errno.h>
#include <poll.h>
#include <pthread.h>
#include <signal.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/eventfd.h>
#include <sys/select.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

/* How long `hold` sits in epoll_wait with nothing ready, and how long before its event arrives.
   The driver takes its two pictures inside this, 70 s apart. */
#define HOLD_MS 90000
#define HOLD_EVENT_MS 86000

static int failures;

static long long now_ms(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (long long) ts.tv_sec * 1000 + ts.tv_nsec / 1000000;
}

static void sleep_ms(long ms) {
    struct timespec ts = { .tv_sec = ms / 1000, .tv_nsec = (ms % 1000) * 1000000L };
    nanosleep(&ts, 0);
}

static void say(const char *name, int ok, const char *fmt, ...) {
    va_list ap;
    fputs("procwait: ", stdout);
    fputs(name, stdout);
    if (ok) {
        fputs(" ok\n", stdout);
    } else {
        failures++;
        fputs(" WRONG ", stdout);
        va_start(ap, fmt);
        vfprintf(stdout, fmt, ap);
        va_end(ap);
        fputc('\n', stdout);
    }
    fflush(stdout);
}

/* An epoll set with one eventfd in it, which is ready when nobody has written to it yet. */
static int make_pair(int *efd_out) {
    int efd = eventfd(0, EFD_NONBLOCK);
    if (efd < 0)
        return -1;
    int ep = epoll_create1(0);
    if (ep < 0) {
        close(efd);
        return -1;
    }
    struct epoll_event ev = { .events = EPOLLIN, .data.fd = efd };
    if (epoll_ctl(ep, EPOLL_CTL_ADD, efd, &ev) != 0) {
        close(efd);
        close(ep);
        return -1;
    }
    *efd_out = efd;
    return ep;
}

struct nap {
    long want_ms;   /* how long this one means to wait */
    long dur_ms;    /* what it measured */
    int rc;         /* what the call returned */
    int err;
    int kind;       /* 0 epoll_wait, 1 ppoll, 2 pselect */
};

#define KIND_EPOLL 0
#define KIND_PPOLL 1
#define KIND_PSELECT 2

/* One thread, one set of its own, one wait with a timeout and nothing to wake it. */
static void *napper(void *arg) {
    struct nap *n = arg;
    int efd, ep = make_pair(&efd);
    struct pollfd pfd;
    fd_set rfds;
    struct timespec ts;
    struct epoll_event ev[4];
    long long from = now_ms();
    n->dur_ms = -1;
    if (ep < 0) {
        n->err = errno;
        n->rc = -1;
        return n;
    }
    switch (n->kind) {
    case KIND_EPOLL:
        n->rc = epoll_wait(ep, ev, 4, (int) n->want_ms);
        n->err = errno;
        break;
    case KIND_PPOLL:
        pfd.fd = efd;
        pfd.events = POLLIN;
        ts.tv_sec = n->want_ms / 1000;
        ts.tv_nsec = (n->want_ms % 1000) * 1000000L;
        n->rc = ppoll(&pfd, 1, &ts, 0);
        n->err = errno;
        break;
    default:
        FD_ZERO(&rfds);
        FD_SET(efd, &rfds);
        ts.tv_sec = n->want_ms / 1000;
        ts.tv_nsec = (n->want_ms % 1000) * 1000000L;
        n->rc = pselect(efd + 1, &rfds, 0, 0, &ts, 0);
        n->err = errno;
        break;
    }
    n->dur_ms = now_ms() - from;
    close(efd);
    close(ep);
    return n;
}

/* A thread that wakes something up, however many milliseconds later. */
struct rouse {
    int efd;
    long ms;
    int signal;
    pthread_t whom;
};

static void *rouser(void *arg) {
    struct rouse *r = arg;
    sleep_ms(r->ms);
    if (r->signal)
        pthread_kill(r->whom, r->signal);
    else {
        unsigned long long one = 1;
        if (write(r->efd, &one, sizeof one) != sizeof one)
            fprintf(stderr, "procwait: the waking write failed: %s\n", strerror(errno));
    }
    return 0;
}

/* Two waits at once, each meant to end at its own time. */
static void two(const char *name, int kind) {
    struct nap long_one = { .want_ms = 4000, .kind = kind };
    struct nap short_one = { .want_ms = 1000, .kind = kind };
    pthread_t tl, ts2;
    if (pthread_create(&tl, 0, napper, &long_one) != 0 || pthread_create(&ts2, 0, napper, &short_one) != 0) {
        say(name, 0, "cannot start the two waiting threads: %s", strerror(errno));
        return;
    }
    pthread_join(ts2, 0);
    pthread_join(tl, 0);
    if (long_one.err || short_one.err)
        say(name, 0, "errno %d and %d", long_one.err, short_one.err);
    else if (long_one.rc != 0 || short_one.rc != 0)
        say(name, 0, "returned %d and %d, not 0 for a timeout", long_one.rc, short_one.rc);
    else if (short_one.dur_ms < 700 || short_one.dur_ms > 3000)
        say(name, 0, "the short one lasted %lld ms", short_one.dur_ms);
    else if (long_one.dur_ms < 3300 || long_one.dur_ms > 9000)
        say(name, 0, "the long one lasted %lld ms", long_one.dur_ms);
    else if (long_one.dur_ms < short_one.dur_ms + 1500)
        say(name, 0, "both ended together, %lld and %lld ms", long_one.dur_ms, short_one.dur_ms);
    else
        say(name, 1, "");
}

/* (a) */
static void case_a(void) {
    int efd, ep = make_pair(&efd);
    struct rouse r = { .efd = efd, .ms = 3000 };
    pthread_t th;
    struct epoll_event ev[4];
    long long from;
    int n;
    if (ep < 0) {
        say("a", 0, "cannot set up: %s", strerror(errno));
        return;
    }
    pthread_create(&th, 0, rouser, &r);
    from = now_ms();
    n = epoll_wait(ep, ev, 4, -1);
    long long dur = now_ms() - from;
    pthread_join(th, 0);
    if (n != 1)
        say("a", 0, "epoll_wait with no end returned %d after %lld ms, errno %d", n, dur, errno);
    else if (dur < 2500 || dur > 12000)
        say("a", 0, "epoll_wait returned 1 but after %lld ms", dur);
    else
        say("a", 1, "");
    close(efd);
    close(ep);
}

/* (hold) the same wait, long, so the driver can watch the desktop while we are not on a core */
static void case_hold(void) {
    int efd, ep = make_pair(&efd);
    struct rouse r = { .efd = efd, .ms = HOLD_EVENT_MS };
    pthread_t th;
    struct epoll_event ev[4];
    long long from;
    int n;
    if (ep < 0) {
        say("hold", 0, "cannot set up: %s", strerror(errno));
        return;
    }
    pthread_create(&th, 0, rouser, &r);
    from = now_ms();
    n = epoll_wait(ep, ev, 4, (int) HOLD_MS);
    long long dur = now_ms() - from;
    pthread_join(th, 0);
    if (n != 1)
        say("hold", 0, "returned %d after %lld ms, errno %d", n, dur, errno);
    else if (dur < HOLD_EVENT_MS - 2000 || dur > HOLD_MS + 5000)
        say("hold", 0, "returned 1 but after %lld ms", dur);
    else
        say("hold", 1, "");
    close(efd);
    close(ep);
}

/* (b) */
static void case_b(void) {
    struct nap n = { .want_ms = 500, .kind = KIND_EPOLL };
    napper(&n);
    if (n.rc != 0)
        say("b", 0, "epoll_wait for 500 ms returned %d, errno %d", n.rc, n.err);
    else if (n.dur_ms < 450 || n.dur_ms > 1500)
        say("b", 0, "epoll_wait for 500 ms returned 0 after %lld ms", n.dur_ms);
    else
        say("b", 1, "");
}

/* (e) */
static volatile sig_atomic_t hits;
static void on_usr1(int n) {
    (void) n;
    hits++;
}

static void case_e(void) {
    int efd, ep = make_pair(&efd);
    struct sigaction sa;
    sigset_t usr1;
    pthread_t th;
    struct rouse r;
    struct epoll_event ev[4];
    long long from, dur;
    int n;
    if (ep < 0) {
        say("e", 0, "cannot set up: %s", strerror(errno));
        return;
    }
    memset(&sa, 0, sizeof sa);
    sa.sa_handler = on_usr1;              /* no SA_RESTART: the wait has to come back */
    sigemptyset(&sa.sa_mask);
    sigaction(SIGUSR1, &sa, 0);
    sigemptyset(&usr1);
    sigaddset(&usr1, SIGUSR1);
    sigprocmask(SIG_UNBLOCK, &usr1, 0);
    r.efd = -1;
    r.ms = 400;
    r.signal = SIGUSR1;
    r.whom = pthread_self();
    pthread_create(&th, 0, rouser, &r);
    from = now_ms();
    n = epoll_wait(ep, ev, 4, -1);
    dur = now_ms() - from;
    pthread_join(th, 0);
    if (n != -1 || errno != EINTR)
        say("e", 0, "the signal left %d with errno %d after %lld ms, handler ran %d times",
            n, errno, dur, (int) hits);
    else {
        struct nap nap2 = { .want_ms = 500, .kind = KIND_EPOLL };
        napper(&nap2);
        if (nap2.rc != 0)
            say("e", 0, "interrupted, then the next epoll_wait returned %d, errno %d", nap2.rc, nap2.err);
        else if (nap2.dur_ms < 450 || nap2.dur_ms > 1500)
            say("e", 0, "interrupted, then the next 500 ms wait lasted %lld ms, so the old deadline "
                        "was still in the table", nap2.dur_ms);
        else
            say("e", 1, "");
    }
    close(efd);
    close(ep);
}

/* (f) */
static void case_f(void) {
    long long from = now_ms();
    pid_t kid = fork();
    if (kid == 0) {
        struct nap n = { .want_ms = 1000, .kind = KIND_EPOLL };
        napper(&n);
        _exit(n.rc == 0 && n.dur_ms >= 700 && n.dur_ms <= 4000 ? 0 : 3);
    }
    if (kid < 0) {
        say("f", 0, "fork failed: %s", strerror(errno));
        return;
    }
    int status = 0;
    pid_t got = waitpid(kid, &status, 0);
    long long dur = now_ms() - from;
    if (got != kid)
        say("f", 0, "waitpid gave %d with errno %d", got, errno);
    else if (!WIFEXITED(status) || WEXITSTATUS(status) != 0)
        say("f", 0, "the child left %d", status);
    else if (dur < 700 || dur > 5000)
        say("f", 0, "the child waited %lld ms", dur);
    else
        say("f", 1, "");
}

int main(void) {
    printf("procwait: begin pid %d\n", getpid());
    fflush(stdout);
    case_a();
    case_hold();
    case_b();
    two("c", KIND_EPOLL);
    two("d-ppoll", KIND_PPOLL);
    two("d-pselect", KIND_PSELECT);
    case_e();
    case_f();
    printf("procwait: end failures %d\n", failures);
    fflush(stdout);
    return failures ? 1 : 0;
}
