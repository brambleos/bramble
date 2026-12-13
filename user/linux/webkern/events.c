#include "common.h"

#include <sys/eventfd.h>
#include <sys/resource.h>
#include <sys/signalfd.h>
#include <sys/timerfd.h>

#define MANY 600

static int wake_fd;

static void *wake_later(void *arg) {
    sleep_ms((long)arg);
    uint64_t one = 1;
    write(wake_fd, &one, 8);
    return NULL;
}

static void eventfds(void) {
    uint64_t v = 0;
    int fd = eventfd(0, EFD_SEMAPHORE | EFD_NONBLOCK | EFD_CLOEXEC);
    check(fd >= 0 && cloexec(fd) && (fcntl(fd, F_GETFL) & O_NONBLOCK), "eventfd EFD_SEMAPHORE|EFD_NONBLOCK|EFD_CLOEXEC");
    v = 3;
    write(fd, &v, 8);
    int ones = 0;
    for (int i = 0; i < 3; i++)
        if (read(fd, &v, 8) == 8 && v == 1) ones++;
    errno = 0;
    check(ones == 3 && read(fd, &v, 8) < 0 && errno == EAGAIN, "EFD_SEMAPHORE reads 1 three times, then EAGAIN");
    close(fd);

    fd = eventfd(5, EFD_NONBLOCK);
    v = 2;
    write(fd, &v, 8);
    check(read(fd, &v, 8) == 8 && v == 7, "a plain eventfd sums its writes (%llu)", (unsigned long long)v);
    errno = 0;
    v = UINT64_MAX;
    check(write(fd, &v, 8) < 0 && errno == EINVAL, "writing 2^64-1 gives EINVAL");
    v = UINT64_MAX - 1;
    write(fd, &v, 8);
    v = 1;
    errno = 0;
    check(write(fd, &v, 8) < 0 && errno == EAGAIN, "a full eventfd gives EAGAIN without blocking");
    errno = 0;
    check(read(fd, &v, 4) < 0 && errno == EINVAL, "a 4-byte read gives EINVAL");
    struct pollfd pf = { fd, POLLIN | POLLOUT, 0 };
    check(poll(&pf, 1, 0) == 1 && (pf.revents & POLLIN) && !(pf.revents & POLLOUT), "a full eventfd polls readable, not writable");
    close(fd);

    fd = eventfd(0, 0);
    wake_fd = fd;
    pthread_t t;
    pthread_create(&t, NULL, wake_later, (void *)40L);
    long t0 = now_ms();
    check(read(fd, &v, 8) == 8 && v == 1 && now_ms() - t0 >= 25, "a blocking eventfd read wakes when another thread writes (%ld ms)", now_ms() - t0);
    pthread_join(t, NULL);
    close(fd);
}

static void timerfds(void) {
    int fd = timerfd_create(CLOCK_MONOTONIC, TFD_NONBLOCK | TFD_CLOEXEC);
    check(fd >= 0 && cloexec(fd), "timerfd_create CLOCK_MONOTONIC TFD_NONBLOCK|TFD_CLOEXEC");
    uint64_t n = 0;
    errno = 0;
    check(read(fd, &n, 8) < 0 && errno == EAGAIN, "an unarmed timerfd gives EAGAIN");
    struct itimerspec its = { { 0, 0 }, { 0, 50 * 1000000 } }, cur;
    long t0 = now_ms();
    check(timerfd_settime(fd, 0, &its, NULL) == 0, "arm a relative 50 ms one-shot");
    check(timerfd_gettime(fd, &cur) == 0 && cur.it_value.tv_nsec > 0 && cur.it_value.tv_nsec <= 50 * 1000000, "timerfd_gettime shows the time left (%ld ns)", cur.it_value.tv_nsec);
    struct pollfd pf = { fd, POLLIN, 0 };
    int r = poll(&pf, 1, 2000);
    long el = now_ms() - t0;
    check(r == 1 && el >= 45 && el < 500 && read(fd, &n, 8) == 8 && n == 1, "the one-shot fires once after about 50 ms (%ld ms)", el);
    errno = 0;
    check(read(fd, &n, 8) < 0 && errno == EAGAIN, "and then reads EAGAIN");

    its = (struct itimerspec){ { 0, 20 * 1000000 }, { 0, 20 * 1000000 } };
    timerfd_settime(fd, 0, &its, NULL);
    sleep_ms(110);
    n = 0;
    read(fd, &n, 8);
    check(n >= 4 && n <= 7, "a 20 ms interval counts about 5 expiries in 110 ms (%llu)", (unsigned long long)n);
    its = (struct itimerspec){ { 0, 0 }, { 0, 0 } };
    timerfd_settime(fd, 0, &its, &cur);
    check(cur.it_interval.tv_nsec == 20 * 1000000, "disarming returns the old interval");
    sleep_ms(30);
    errno = 0;
    check(read(fd, &n, 8) < 0 && errno == EAGAIN, "a disarmed timer stays quiet");

    struct timespec now;
    clock_gettime(CLOCK_MONOTONIC, &now);
    its.it_value = now;
    its.it_value.tv_nsec += 30 * 1000000;
    if (its.it_value.tv_nsec >= 1000000000) {
        its.it_value.tv_sec++;
        its.it_value.tv_nsec -= 1000000000;
    }
    t0 = now_ms();
    check(timerfd_settime(fd, TFD_TIMER_ABSTIME, &its, NULL) == 0, "arm an absolute timer 30 ms ahead");
    r = poll(&pf, 1, 2000);
    el = now_ms() - t0;
    check(r == 1 && el >= 25 && el < 500, "the absolute timer fires on time (%ld ms)", el);
    read(fd, &n, 8);
    its.it_value = now;
    t0 = now_ms();
    timerfd_settime(fd, TFD_TIMER_ABSTIME, &its, NULL);
    check(poll(&pf, 1, 1000) == 1 && now_ms() - t0 < 50, "an absolute time already past fires at once");
    read(fd, &n, 8);
    close(fd);

    fd = timerfd_create(CLOCK_MONOTONIC, 0);
    its = (struct itimerspec){ { 0, 0 }, { 0, 30 * 1000000 } };
    timerfd_settime(fd, 0, &its, NULL);
    t0 = now_ms();
    check(read(fd, &n, 8) == 8 && n == 1 && now_ms() - t0 >= 25, "a blocking read waits for the timer (%ld ms)", now_ms() - t0);
    close(fd);

    int rt = timerfd_create(CLOCK_REALTIME, TFD_NONBLOCK);
    int bt = timerfd_create(CLOCK_BOOTTIME, TFD_NONBLOCK);
    check(rt >= 0, "timerfd_create CLOCK_REALTIME");
    check(bt >= 0, "timerfd_create CLOCK_BOOTTIME");
    close(rt);
    close(bt);
}

enum { K_SOCK = 1, K_EVENT, K_TIMER, K_PIPE, K_SIGNAL };

static void mixed_epoll(void) {
    int s[2], p[2];
    socketpair(AF_UNIX, SOCK_SEQPACKET, 0, s);
    pipe2(p, O_CLOEXEC | O_NONBLOCK);
    int efd = eventfd(0, EFD_NONBLOCK);
    int tfd = timerfd_create(CLOCK_MONOTONIC, TFD_NONBLOCK);
    sigset_t set;
    sigemptyset(&set);
    sigaddset(&set, SIGUSR2);
    pthread_sigmask(SIG_BLOCK, &set, NULL);
    int sfd = signalfd(-1, &set, SFD_NONBLOCK | SFD_CLOEXEC);
    check(sfd >= 0, "signalfd for SIGUSR2");
    int ep = epoll_create1(EPOLL_CLOEXEC);
    check(ep >= 0 && cloexec(ep), "epoll_create1(EPOLL_CLOEXEC)");
    int fds[5] = { s[1], efd, tfd, p[0], sfd };
    int ok = 1;
    for (int i = 0; i < 5; i++) {
        struct epoll_event ev = { .events = EPOLLIN, .data.u64 = 0x1000 + i + 1 };
        ok = ok && epoll_ctl(ep, EPOLL_CTL_ADD, fds[i], &ev) == 0;
    }
    check(ok, "one epoll set holds a unix socket, eventfd, timerfd, pipe and signalfd");
    struct epoll_event ev, out[16];
    errno = 0;
    ev = (struct epoll_event){ .events = EPOLLIN };
    check(epoll_ctl(ep, EPOLL_CTL_ADD, efd, &ev) < 0 && errno == EEXIST, "adding the same fd twice gives EEXIST");
    check(epoll_wait(ep, out, 16, 0) == 0, "nothing ready yet");
    send(s[0], "m", 1, 0);
    uint64_t one = 1;
    write(efd, &one, 8);
    struct itimerspec its = { { 0, 0 }, { 0, 10 * 1000000 } };
    timerfd_settime(tfd, 0, &its, NULL);
    write(p[1], "p", 1);
    kill(getpid(), SIGUSR2);
    sleep_ms(30);
    int n = epoll_wait(ep, out, 16, 1000);
    unsigned seen = 0;
    for (int i = 0; i < n; i++)
        if (out[i].events & EPOLLIN) seen |= 1u << (out[i].data.u64 - 0x1000);
    check(n == 5 && seen == 0x3e, "all five kinds report EPOLLIN with their own data (n=%d, mask %#x)", n, seen);
    struct signalfd_siginfo si;
    check(read(sfd, &si, sizeof si) == sizeof si && si.ssi_signo == SIGUSR2 && si.ssi_pid == (uint32_t)getpid(), "signalfd reads SIGUSR2 from this process");
    char buf[8];
    recv(s[1], buf, sizeof buf, 0);
    read(efd, &one, 8);
    read(tfd, &one, 8);
    read(p[0], buf, sizeof buf);
    check(epoll_wait(ep, out, 16, 0) == 0, "all quiet once each is read");

    ev = (struct epoll_event){ .events = EPOLLIN | EPOLLET, .data.u64 = 77 };
    check(epoll_ctl(ep, EPOLL_CTL_MOD, efd, &ev) == 0, "EPOLL_CTL_MOD to EPOLLET");
    write(efd, &one, 8);
    n = epoll_wait(ep, out, 16, 0);
    check(n == 1 && out[0].data.u64 == 77, "EPOLLET reports the new write with the new data");
    check(epoll_wait(ep, out, 16, 0) == 0, "EPOLLET does not repeat while the fd stays readable");
    write(efd, &one, 8);
    check(epoll_wait(ep, out, 16, 0) == 1, "EPOLLET reports the next write");
    read(efd, &one, 8);

    ev = (struct epoll_event){ .events = EPOLLIN | EPOLLONESHOT, .data.u64 = 88 };
    epoll_ctl(ep, EPOLL_CTL_MOD, efd, &ev);
    write(efd, &one, 8);
    check(epoll_wait(ep, out, 16, 0) == 1, "EPOLLONESHOT reports once");
    write(efd, &one, 8);
    check(epoll_wait(ep, out, 16, 0) == 0, "EPOLLONESHOT stays disarmed after that");
    check(epoll_ctl(ep, EPOLL_CTL_MOD, efd, &ev) == 0 && epoll_wait(ep, out, 16, 0) == 1, "EPOLL_CTL_MOD re-arms EPOLLONESHOT");
    read(efd, &one, 8);

    ev = (struct epoll_event){ .events = EPOLLOUT, .data.u64 = 99 };
    epoll_ctl(ep, EPOLL_CTL_MOD, efd, &ev);
    n = epoll_wait(ep, out, 16, 0);
    check(n == 1 && out[0].data.u64 == 99 && (out[0].events & EPOLLOUT), "EPOLL_CTL_MOD switches to EPOLLOUT");
    check(epoll_ctl(ep, EPOLL_CTL_DEL, efd, NULL) == 0 && epoll_wait(ep, out, 16, 0) == 0, "EPOLL_CTL_DEL removes it");
    errno = 0;
    check(epoll_ctl(ep, EPOLL_CTL_DEL, efd, NULL) < 0 && errno == ENOENT, "deleting it again gives ENOENT");

    write(p[1], "q", 1);
    close(p[0]);
    check(epoll_wait(ep, out, 16, 0) == 0, "closing a watched fd drops it from the set");

    wake_fd = efd;
    ev = (struct epoll_event){ .events = EPOLLIN, .data.u64 = 5 };
    epoll_ctl(ep, EPOLL_CTL_ADD, efd, &ev);
    pthread_t t;
    pthread_create(&t, NULL, wake_later, (void *)40L);
    long t0 = now_ms();
    n = epoll_wait(ep, out, 16, 5000);
    check(n == 1 && now_ms() - t0 >= 25, "a blocked epoll_wait wakes when another thread writes (%ld ms)", now_ms() - t0);
    pthread_join(t, NULL);
    read(efd, &one, 8);

    sigset_t old;
    sigemptyset(&old);
    struct timespec ts = { 0, 50 * 1000000 };
    t0 = now_ms();
    n = (int)syscall(SYS_epoll_pwait2, ep, out, 16, &ts, &old, 8);
    check(n == 0 && now_ms() - t0 >= 45, "epoll_pwait2 times out after 50 ms (%ld ms)", now_ms() - t0);

    int inner = epoll_create1(0);
    ev = (struct epoll_event){ .events = EPOLLIN, .data.u64 = 6 };
    epoll_ctl(inner, EPOLL_CTL_ADD, efd, &ev);
    epoll_ctl(ep, EPOLL_CTL_DEL, efd, NULL);
    int nested = epoll_ctl(ep, EPOLL_CTL_ADD, inner, &ev) == 0;
    write(efd, &one, 8);
    if (nested) check(epoll_wait(ep, out, 16, 100) == 1, "an epoll fd inside another epoll set reports readiness");
    else note("nested epoll sets are refused (errno %d)", errno);
    close(inner);
    close(ep);
    close(sfd);
    pthread_sigmask(SIG_UNBLOCK, &set, NULL);
    close(s[0]);
    close(s[1]);
    close(p[1]);
    close(efd);
    close(tfd);
}

static void many(void) {
    struct rlimit rl;
    getrlimit(RLIMIT_NOFILE, &rl);
    note("RLIMIT_NOFILE soft %llu hard %llu", (unsigned long long)rl.rlim_cur, (unsigned long long)rl.rlim_max);
    if (rl.rlim_cur < MANY + 64 && rl.rlim_max >= MANY + 64) {
        rl.rlim_cur = MANY + 64;
        setrlimit(RLIMIT_NOFILE, &rl);
    }
    static int fds[MANY];
    int made = 0;
    for (int i = 0; i < MANY; i++) {
        fds[i] = eventfd(0, EFD_NONBLOCK | EFD_CLOEXEC);
        if (fds[i] < 0) break;
        made++;
    }
    check(made == MANY, "open %d eventfds (got %d)", MANY, made);
    int ep = epoll_create1(0);
    int ok = 1;
    for (int i = 0; i < made; i++) {
        struct epoll_event ev = { .events = EPOLLIN, .data.u32 = i };
        ok = ok && epoll_ctl(ep, EPOLL_CTL_ADD, fds[i], &ev) == 0;
    }
    check(ok, "add them all to one epoll set");
    uint64_t one = 1;
    int want = 0;
    for (int i = 0; i < made; i += 7) {
        write(fds[i], &one, 8);
        want++;
    }
    struct epoll_event out[64];
    static char hit[MANY];
    memset(hit, 0, sizeof hit);
    int total = 0, rounds = 0, wrong = 0;
    long t0 = now_us();
    while (rounds++ < 100) {
        int n = epoll_wait(ep, out, 64, 0);
        if (n <= 0) break;
        for (int k = 0; k < n; k++) {
            unsigned i = out[k].data.u32;
            if (i % 7 || hit[i]) wrong++;
            hit[i] = 1;
            uint64_t v;
            read(fds[i], &v, 8);
            total++;
        }
    }
    check(total == want && !wrong, "64 at a time, epoll_wait returns exactly the %d ready fds (got %d, %d wrong, %ld us)", want, total, wrong, now_us() - t0);
    struct pollfd *pf = calloc(made, sizeof *pf);
    for (int i = 0; i < made; i++) pf[i] = (struct pollfd){ fds[i], POLLIN, 0 };
    write(fds[made - 1], &one, 8);
    write(fds[made / 2], &one, 8);
    int n = poll(pf, made, 0);
    check(n == 2 && (pf[made - 1].revents & POLLIN) && (pf[made / 2].revents & POLLIN), "poll over %d fds finds the 2 ready ones", made);
    free(pf);
    close(ep);
    for (int i = 0; i < made; i++) close(fds[i]);
}

void test_events(void) {
    eventfds();
    timerfds();
    mixed_epoll();
    many();
}
