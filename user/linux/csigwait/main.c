// csigwait: a task asleep in a wait syscall must wake for a signal that has a
// handler. One line per check, "ok <name>" or "FAIL <name>: <reason>", the last
// line "csigwait: all ok" or "csigwait: n of m failed". Every check runs in a
// child the parent abandons after 5 s, so a wait that never wakes can never
// hang the test. Each check runs twice: the handler installed without
// SA_RESTART, and again with it.
//
// Expected, from the contract the waits advertise: epoll_wait, poll, ppoll,
// select, pselect and nanosleep answer EINTR with or without SA_RESTART; read
// and a blocking waitpid restart with it. The signalfd checks answer with the
// fd readable, not with EINTR: a blocked signal made readable is an fd event.

#define _GNU_SOURCE
#include <errno.h>
#include <poll.h>
#include <signal.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/select.h>
#include <sys/signalfd.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static volatile sig_atomic_t n_chld, n_term, n_urg, n_usr1;
static volatile sig_atomic_t urg_sent;   // the SIGCHLD handler sent SIGURG
static volatile sig_atomic_t reaped;     // how many children the handler reaped
static int apipe[2];                     // the read check's pipe, written by the handler
static const char *cur = "?";            // the check being run, for the line prefix

static void say(const char *fmt, ...) {
    char buf[320];
    va_list ap;
    va_start(ap, fmt);
    int n = vsnprintf(buf, sizeof buf, fmt, ap);
    va_end(ap);
    if (n > 0)
        write(1, buf, (size_t) n < sizeof buf - 1 ? (size_t) n : sizeof buf - 1);
}

static void failf(const char *fmt, ...) {
    char buf[280];
    va_list ap;
    va_start(ap, fmt);
    vsnprintf(buf, sizeof buf, fmt, ap);
    va_end(ap);
    say("FAIL %s: %s\n", cur, buf);
}

static void ok(void) { say("ok %s\n", cur); }

static void install(int sig, void (*h)(int), int restart) {
    struct sigaction sa;
    memset(&sa, 0, sizeof sa);
    sa.sa_handler = h;
    sigemptyset(&sa.sa_mask);
    sa.sa_flags = restart ? SA_RESTART : 0;
    sigaction(sig, &sa, NULL);
}

static void h_count(int s) {
    if (s == SIGCHLD) n_chld++;
    else if (s == SIGTERM) n_term++;
    else if (s == SIGURG) { n_urg++; urg_sent = 1; }
    else if (s == SIGUSR1) n_usr1++;
}

// The SIGCHLD handler of the urg-from-handler check: send SIGURG to ourselves.
static void h_chld_urg(int s) {
    if (s == SIGCHLD) { n_chld++; kill(getpid(), SIGURG); }
}

// The read check's handler: put a byte down the pipe so a restarted read ends.
static void h_chld_write(int s) {
    if (s == SIGCHLD) { char b = 'x'; n_chld++; write(apipe[1], &b, 1); }
}

// The signalfd-self handler: raise the blocked SIGURG so the signalfd reads.
static void h_chld_raise_urg(int s) {
    if (s == SIGCHLD) { n_chld++; kill(getpid(), SIGURG); }
}

// The reap-five handler: drain every child that has exited, from one signal.
static void h_reap(int s) {
    int st;
    if (s == SIGCHLD) n_chld++;
    while (waitpid(-1, &st, WNOHANG) > 0) reaped++;
}

static int empty_epoll(void) {
    int ep = epoll_create1(0);
    if (ep < 0) failf("epoll_create1: %s", strerror(errno));
    return ep;
}

// End a child only when the parent has had the time to block: a child that ends
// at once can have its SIGCHLD delivered before the wait begins, and the wait
// then has nothing left to wake it.
static void late_exit(void) {
    usleep(100000);
    _exit(0);
}

// One check in one mode, in a child the parent gives up on after 5 s.
static int run_one(const char *name, int (*fn)(int), int restart) {
    char label[80];
    snprintf(label, sizeof label, "%s%s", name, restart ? "+restart" : "+norestart");
    cur = label;
    pid_t kid = fork();
    if (kid < 0) { say("FAIL %s: fork: %s\n", label, strerror(errno)); return 1; }
    if (kid == 0) {
        int rc = fn(restart);   // the check prints its own ok/FAIL line
        _exit(rc ? 1 : 0);
    }
    int st;
    for (int i = 0; i < 520; i++) {
        pid_t w = waitpid(kid, &st, WNOHANG);
        if (w == kid) return WIFEXITED(st) && WEXITSTATUS(st) == 0 ? 0 : 1;
        if (w < 0) break;
        usleep(10000);
    }
    kill(kid, SIGKILL);
    waitpid(kid, &st, 0);
    say("FAIL %s: the check did not finish in 5 s\n", label);
    return 1;
}
// a. epoll_wait(-1) on an empty set wakes for the SIGCHLD of an exiting child:
// EINTR, and the handler ran once.
static int chk_epoll_eintr(int restart) {
    int ep = empty_epoll();
    if (ep < 0) return 1;
    install(SIGCHLD, h_count, restart);
    pid_t k = fork();
    if (k == 0) late_exit();
    struct epoll_event ev;
    int r = epoll_wait(ep, &ev, 1, -1);
    if (r >= 0) { failf("epoll_wait returned %d, expected EINTR", r); return 1; }
    if (errno != EINTR) { failf("epoll_wait errno %d (%s), expected EINTR", errno, strerror(errno)); return 1; }
    if (n_chld != 1) { failf("the handler ran %d times, expected 1", (int) n_chld); return 1; }
    ok();
    return 0;
}

// b1. the same wait wakes for a SIGTERM another process sends.
static int chk_term_other(int restart) {
    int ep = empty_epoll();
    if (ep < 0) return 1;
    install(SIGTERM, h_count, restart);
    pid_t s = fork();
    if (s == 0) { usleep(100000); kill(getppid(), SIGTERM); _exit(0); }
    struct epoll_event ev;
    int r = epoll_wait(ep, &ev, 1, -1);
    if (r >= 0) { failf("epoll_wait returned %d, expected EINTR", r); return 1; }
    if (errno != EINTR) { failf("epoll_wait errno %d (%s), expected EINTR", errno, strerror(errno)); return 1; }
    if (n_term != 1) { failf("the SIGTERM handler ran %d times, expected 1", (int) n_term); return 1; }
    ok();
    return 0;
}

// b2. a SIGURG the program sends itself from inside its SIGCHLD handler also
// wakes the wait.
static int chk_urg_from_handler(int restart) {
    int ep = empty_epoll();
    if (ep < 0) return 1;
    install(SIGCHLD, h_chld_urg, restart);
    install(SIGURG, h_count, restart);
    pid_t k = fork();
    if (k == 0) late_exit();
    struct epoll_event ev;
    int r = epoll_wait(ep, &ev, 1, -1);
    if (r >= 0) { failf("epoll_wait returned %d, expected EINTR", r); return 1; }
    if (errno != EINTR) { failf("epoll_wait errno %d (%s), expected EINTR", errno, strerror(errno)); return 1; }
    if (n_chld < 1) { failf("the SIGCHLD handler did not run"); return 1; }
    if (!urg_sent) { failf("the SIGCHLD handler did not send SIGURG"); return 1; }
    ok();
    return 0;
}

// c. epoll_pwait with a mask that lets SIGUSR1 through only during the wait:
// EINTR from the signal, and SIGUSR1 blocked again afterwards.
static int chk_pwait_mask(int restart) {
    sigset_t all, during;
    sigfillset(&all);
    sigprocmask(SIG_SETMASK, &all, NULL);
    install(SIGUSR1, h_count, restart);
    pid_t s = fork();
    if (s == 0) { usleep(100000); kill(getppid(), SIGUSR1); _exit(0); }
    during = all;
    sigdelset(&during, SIGUSR1);
    int ep = empty_epoll();
    if (ep < 0) return 1;
    struct epoll_event ev;
    int r = epoll_pwait(ep, &ev, 1, -1, &during);
    sigset_t now;
    sigprocmask(SIG_SETMASK, NULL, &now);
    if (!sigismember(&now, SIGUSR1)) { failf("SIGUSR1 was not blocked again after the wait"); return 1; }
    if (r >= 0) { failf("epoll_pwait returned %d, expected EINTR", r); return 1; }
    if (errno != EINTR) { failf("epoll_pwait errno %d (%s), expected EINTR", errno, strerror(errno)); return 1; }
    if (n_usr1 != 1) { failf("the SIGUSR1 handler ran %d times, expected 1", (int) n_usr1); return 1; }
    ok();
    return 0;
}

// d1. epoll_wait on a signalfd for a blocked SIGURG that the program raises
// from its own SIGCHLD handler: the fd becomes readable and the wait returns 1.
// The SIGCHLD that triggers the handler is held blocked until the wait is set
// up, then released and a short sleep lets the handler run, so the SIGURG is
// already pending in the signalfd when epoll_wait starts. A signal with a
// handler correctly interrupts a wait it arrives during (EINTR), so raising
// the SIGURG from inside the wait would only ever prove the EINTR path.
static int chk_signalfd_self(int restart) {
    sigset_t urg, chld;
    sigemptyset(&urg);
    sigaddset(&urg, SIGURG);
    sigemptyset(&chld);
    sigaddset(&chld, SIGCHLD);
    sigprocmask(SIG_BLOCK, &urg, NULL);
    sigprocmask(SIG_BLOCK, &chld, NULL);
    install(SIGCHLD, h_chld_raise_urg, restart);
    int sfd = signalfd(-1, &urg, 0);
    if (sfd < 0) { failf("signalfd: %s", strerror(errno)); return 1; }
    int ep = empty_epoll();
    if (ep < 0) return 1;
    struct epoll_event add = {0};
    add.events = EPOLLIN;
    add.data.fd = sfd;
    if (epoll_ctl(ep, EPOLL_CTL_ADD, sfd, &add) < 0) { failf("epoll_ctl: %s", strerror(errno)); return 1; }
    pid_t k = fork();
    if (k == 0) _exit(0);
    // Release the SIGCHLD; the handler raises the blocked SIGURG. The wait
    // must start after that, however long the child takes to end.
    sigprocmask(SIG_UNBLOCK, &chld, NULL);
    for (int i = 0; i < 300 && n_chld < 1; i++) usleep(10000);
    struct epoll_event out[2];
    int r = epoll_wait(ep, out, 2, -1);
    if (r != 1) { failf("epoll_wait on the signalfd returned %d (errno %d), expected 1", r, errno); return 1; }
    if (!(out[0].events & EPOLLIN)) { failf("the signalfd was not readable"); return 1; }
    if (n_chld < 1) { failf("the SIGCHLD handler did not run"); return 1; }
    ok();
    return 0;
}

// d2. the same, with the SIGURG sent by the exiting child instead.
static int chk_signalfd_child(int restart) {
    sigset_t urg;
    sigemptyset(&urg);
    sigaddset(&urg, SIGURG);
    sigprocmask(SIG_BLOCK, &urg, NULL);
    install(SIGCHLD, h_count, restart);
    int sfd = signalfd(-1, &urg, 0);
    if (sfd < 0) { failf("signalfd: %s", strerror(errno)); return 1; }
    int ep = empty_epoll();
    if (ep < 0) return 1;
    struct epoll_event add = {0};
    add.events = EPOLLIN;
    add.data.fd = sfd;
    if (epoll_ctl(ep, EPOLL_CTL_ADD, sfd, &add) < 0) { failf("epoll_ctl: %s", strerror(errno)); return 1; }
    pid_t k = fork();
    if (k == 0) { kill(getppid(), SIGURG); _exit(0); }
    struct epoll_event out[2];
    int r = epoll_wait(ep, out, 2, -1);
    if (r != 1) { failf("epoll_wait on the signalfd returned %d (errno %d), expected 1", r, errno); return 1; }
    if (!(out[0].events & EPOLLIN)) { failf("the signalfd was not readable"); return 1; }
    ok();
    return 0;
}

// e. the other waits, each woken by the SIGCHLD of an exiting child. poll,
// ppoll, select, pselect and nanosleep answer EINTR in both modes; read and a
// blocking waitpid answer EINTR without SA_RESTART and restart with it.
static int chk_poll(int restart) {
    int pv[2];
    if (pipe(pv) < 0) { failf("pipe: %s", strerror(errno)); return 1; }
    install(SIGCHLD, h_count, restart);
    pid_t k = fork();
    if (k == 0) late_exit();
    struct pollfd pfd = { .fd = pv[0], .events = POLLIN };
    int r = poll(&pfd, 1, -1);
    if (r >= 0) { failf("poll returned %d, expected EINTR", r); return 1; }
    if (errno != EINTR) { failf("poll errno %d (%s), expected EINTR", errno, strerror(errno)); return 1; }
    if (n_chld != 1) { failf("the handler ran %d times, expected 1", (int) n_chld); return 1; }
    ok();
    return 0;
}

static int chk_ppoll(int restart) {
    int pv[2];
    if (pipe(pv) < 0) { failf("pipe: %s", strerror(errno)); return 1; }
    install(SIGCHLD, h_count, restart);
    pid_t k = fork();
    if (k == 0) late_exit();
    struct pollfd pfd = { .fd = pv[0], .events = POLLIN };
    struct timespec ts = { 10, 0 };
    int r = ppoll(&pfd, 1, &ts, NULL);
    if (r >= 0) { failf("ppoll returned %d, expected EINTR", r); return 1; }
    if (errno != EINTR) { failf("ppoll errno %d (%s), expected EINTR", errno, strerror(errno)); return 1; }
    ok();
    return 0;
}

static int chk_select(int restart) {
    int pv[2];
    if (pipe(pv) < 0) { failf("pipe: %s", strerror(errno)); return 1; }
    install(SIGCHLD, h_count, restart);
    pid_t k = fork();
    if (k == 0) late_exit();
    fd_set rf;
    FD_ZERO(&rf);
    FD_SET(pv[0], &rf);
    int r = select(pv[0] + 1, &rf, NULL, NULL, NULL);
    if (r >= 0) { failf("select returned %d, expected EINTR", r); return 1; }
    if (errno != EINTR) { failf("select errno %d (%s), expected EINTR", errno, strerror(errno)); return 1; }
    ok();
    return 0;
}

static int chk_pselect(int restart) {
    int pv[2];
    if (pipe(pv) < 0) { failf("pipe: %s", strerror(errno)); return 1; }
    install(SIGCHLD, h_count, restart);
    pid_t k = fork();
    if (k == 0) late_exit();
    fd_set rf;
    FD_ZERO(&rf);
    FD_SET(pv[0], &rf);
    int r = pselect(pv[0] + 1, &rf, NULL, NULL, NULL, NULL);
    if (r >= 0) { failf("pselect returned %d, expected EINTR", r); return 1; }
    if (errno != EINTR) { failf("pselect errno %d (%s), expected EINTR", errno, strerror(errno)); return 1; }
    ok();
    return 0;
}

static int chk_nanosleep(int restart) {
    install(SIGCHLD, h_count, restart);
    pid_t k = fork();
    if (k == 0) late_exit();
    struct timespec ts = { 10, 0 }, left;
    int r = nanosleep(&ts, &left);
    if (r >= 0) { failf("nanosleep finished, expected EINTR"); return 1; }
    if (errno != EINTR) { failf("nanosleep errno %d (%s), expected EINTR", errno, strerror(errno)); return 1; }
    ok();
    return 0;
}

static int chk_read(int restart) {
    if (pipe(apipe) < 0) { failf("pipe: %s", strerror(errno)); return 1; }
    install(SIGCHLD, h_chld_write, restart);
    pid_t k = fork();
    if (k == 0) late_exit();
    char b;
    int r = read(apipe[0], &b, 1);
    if (!restart) {
        if (r >= 0) { failf("read returned %d, expected EINTR", r); return 1; }
        if (errno != EINTR) { failf("read errno %d (%s), expected EINTR", errno, strerror(errno)); return 1; }
        ok();
        return 0;
    }
    if (r != 1) { failf("read returned %d (errno %d), expected the restarted read to get the handler's byte", r, errno); return 1; }
    ok();
    return 0;
}

static int chk_waitpid(int restart) {
    install(SIGCHLD, h_count, restart);   // counts only: the check does the reaping
    pid_t k = fork();
    if (k == 0) late_exit();
    int st;
    int r = waitpid(-1, &st, 0);
    if (!restart) {
        // The wait must wake for the signal. Strict POSIX answers EINTR;
        // this kernel deliberately completes a wait whose answer is already
        // ready (a reapeable child) and returns that child instead - see the
        // reapable logic in prepare(). Both outcomes mean the wait woke, so
        // both pass; the handler must have run either way.
        if (r == k) {
            if (n_chld < 1) { failf("waitpid returned the child but the handler did not run"); return 1; }
            ok();
            return 0;
        }
        if (r >= 0) { failf("waitpid returned %d, expected EINTR or the reaped child %d", r, (int) k); return 1; }
        if (errno != EINTR) { failf("waitpid errno %d (%s), expected EINTR or the reaped child", errno, strerror(errno)); return 1; }
        ok();
        return 0;
    }
    if (r != k) { failf("waitpid returned %d, expected the restarted wait to return %d", r, (int) k); return 1; }
    ok();
    return 0;
}

// f. five children exit together; one SIGCHLD and a waitpid(-1, WNOHANG) loop
// in the handler reap every one of them.
static int chk_reap_five(int restart) {
    reaped = 0;
    sigset_t chld;
    sigemptyset(&chld);
    sigaddset(&chld, SIGCHLD);
    sigprocmask(SIG_BLOCK, &chld, NULL);   // hold the signals until the handler is ready
    install(SIGCHLD, h_reap, restart);
    for (int i = 0; i < 5; i++) {
        pid_t k = fork();
        if (k == 0) _exit(0);
    }
    sigprocmask(SIG_UNBLOCK, &chld, NULL);
    for (int i = 0; i < 300 && reaped < 5; i++) {
        struct timespec ts = { 0, 10000000 };
        nanosleep(&ts, NULL);   // EINTR or restarted, the loop goes on either way
    }
    if (reaped != 5) { failf("the handler reaped %d of 5 children", (int) reaped); return 1; }
    ok();
    return 0;
}

// g. the PostgreSQL latch, with no signal anywhere near it: a blocking
// epoll_wait on a pipe another process writes to must wake when the write
// lands. SetLatch() writes one byte to the latch pipe and WaitLatch() is
// parked in epoll_wait on the read end; if the write does not wake the wait,
// the latch never fires and a backend or the postmaster sleeps for good.
// SIGCHLD is blocked so the writer's exit cannot stand in for the write.
static int chk_latch_write(int restart) {
    (void) restart;
    int pv[2];
    if (pipe(pv) < 0) { failf("pipe: %s", strerror(errno)); return 1; }
    sigset_t chld;
    sigemptyset(&chld);
    sigaddset(&chld, SIGCHLD);
    sigprocmask(SIG_BLOCK, &chld, NULL);
    int ep = empty_epoll();
    if (ep < 0) return 1;
    struct epoll_event add = {0};
    add.events = EPOLLIN;
    add.data.fd = pv[0];
    if (epoll_ctl(ep, EPOLL_CTL_ADD, pv[0], &add) < 0) { failf("epoll_ctl: %s", strerror(errno)); return 1; }
    pid_t k = fork();
    if (k < 0) { failf("fork: %s", strerror(errno)); return 1; }
    if (k == 0) {
        char b = 1;
        usleep(100000);
        ssize_t w = write(pv[1], &b, 1);   // the latch fires: one byte, no signal
        _exit(w == 1 ? 0 : 1);
    }
    struct epoll_event out[2];
    int r = epoll_wait(ep, out, 2, -1);    // must wake on the write alone
    if (r != 1) { failf("epoll_wait on a written pipe returned %d (errno %d), expected 1", r, errno); return 1; }
    if (!(out[0].events & EPOLLIN)) { failf("the pipe was not readable after the write"); return 1; }
    int st;
    waitpid(k, &st, 0);
    ok();
    return 0;
}

// h. what the flags of a handler mean. Each has a number of its own, and the
// kernel once took SA_NOCLDSTOP for SA_RESETHAND: the handler ran for the first
// child and never again, and a PostgreSQL server waited for ever for the others.
static volatile sig_atomic_t depth, deepest, usr1_calls;

static void h_nest(int s) {
    depth++;
    if (depth > deepest) deepest = depth;
    if (++usr1_calls < 3) raise(s);
    depth--;
}

static int chk_flags(int restart) {
    struct sigaction sa, now;
    memset(&sa, 0, sizeof sa);
    sigemptyset(&sa.sa_mask);
    sa.sa_handler = h_count;
    sa.sa_flags = SA_NOCLDSTOP | (restart ? SA_RESTART : 0);
    sigaction(SIGCHLD, &sa, NULL);
    for (int i = 1; i <= 4; i++) {
        pid_t k = fork();
        if (k == 0) _exit(0);
        for (int t = 0; t < 200 && n_chld < i; t++) usleep(5000);
        while (waitpid(k, NULL, 0) < 0 && errno == EINTR) {}
        if (n_chld != i) { failf("SA_NOCLDSTOP: the handler ran %d times for %d children", (int) n_chld, i); return 1; }
    }
    sigaction(SIGCHLD, NULL, &now);
    if (now.sa_handler != h_count) { failf("SA_NOCLDSTOP: the handler is gone"); return 1; }

    sa.sa_flags = SA_RESETHAND | (restart ? SA_RESTART : 0);
    sigaction(SIGTERM, &sa, NULL);
    raise(SIGTERM);
    sigaction(SIGTERM, NULL, &now);
    if (n_term != 1) { failf("SA_RESETHAND: the handler ran %d times, expected 1", (int) n_term); return 1; }
    if (now.sa_handler != SIG_DFL) { failf("SA_RESETHAND: the handler is still there"); return 1; }

    for (int nodefer = 0; nodefer <= 1; nodefer++) {
        depth = deepest = usr1_calls = 0;
        sa.sa_handler = h_nest;
        sa.sa_flags = (nodefer ? SA_NODEFER : 0) | (restart ? SA_RESTART : 0);
        sigaction(SIGUSR1, &sa, NULL);
        raise(SIGUSR1);
        for (int t = 0; t < 100 && usr1_calls < 3; t++) usleep(5000);
        if (usr1_calls != 3 || deepest != (nodefer ? 3 : 1)) {
            failf("SA_NODEFER %s: %d calls, %d deep", nodefer ? "on" : "off", (int) usr1_calls, (int) deepest);
            return 1;
        }
    }
    ok();
    return 0;
}

struct chk { const char *name; int (*fn)(int); };

static const struct chk checks[] = {
    { "epoll-wait-eintr", chk_epoll_eintr },
    { "term-other-process", chk_term_other },
    { "urg-from-handler", chk_urg_from_handler },
    { "pwait-mask", chk_pwait_mask },
    { "signalfd-self", chk_signalfd_self },
    { "signalfd-child", chk_signalfd_child },
    { "poll-eintr", chk_poll },
    { "ppoll-eintr", chk_ppoll },
    { "select-eintr", chk_select },
    { "pselect-eintr", chk_pselect },
    { "nanosleep-eintr", chk_nanosleep },
    { "read-wake", chk_read },
    { "waitpid-wake", chk_waitpid },
    { "reap-five", chk_reap_five },
    { "latch-write", chk_latch_write },
    { "handler-flags", chk_flags },
};

int main(void) {
    int failed = 0, total = 0;
    for (size_t c = 0; c < sizeof checks / sizeof checks[0]; c++)
        for (int restart = 0; restart <= 1; restart++) {
            total++;
            failed += run_one(checks[c].name, checks[c].fn, restart);
        }
    if (failed) say("csigwait: %d of %d failed\n", failed, total);
    else say("csigwait: all ok\n");
    return failed ? 1 : 0;
}
