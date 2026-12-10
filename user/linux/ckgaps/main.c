#define _GNU_SOURCE
#include <arpa/inet.h>
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <linux/futex.h>
#include <netinet/in.h>
#include <poll.h>
#include <pthread.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/ioctl.h>
#include <sys/signalfd.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <termios.h>
#include <time.h>
#include <unistd.h>

#define BULK (1 << 20)

static int failures;

static void check(int ok, const char *what) {
    if (ok) {
        printf("ok %s\n", what);
    } else {
        printf("BAD %s (errno %d %s)\n", what, errno, strerror(errno));
        failures++;
    }
    fflush(stdout);
}

static long now_ms(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec * 1000 + t.tv_nsec / 1000000;
}

static unsigned char pattern(size_t i, int salt) {
    return (unsigned char)(i * 31 + (i >> 9) + salt);
}

static int write_all(int fd, const void *data, size_t n) {
    const char *p = data;
    while (n) {
        ssize_t k = write(fd, p, n);
        if (k < 0 && errno == EINTR) continue;
        if (k <= 0) return -1;
        p += k;
        n -= k;
    }
    return 0;
}

static size_t read_all(int fd, char *buf, size_t cap) {
    size_t n = 0;
    ssize_t k;
    while (n + 1 < cap && (k = read(fd, buf + n, cap - 1 - n)) != 0) {
        if (k < 0) {
            if (errno == EINTR) continue;
            break;
        }
        n += k;
    }
    buf[n] = 0;
    return n;
}

static void set_addr(struct sockaddr_storage *ss, socklen_t *len, const char *ip, int port) {
    memset(ss, 0, sizeof *ss);
    if (strchr(ip, ':')) {
        struct sockaddr_in6 *a = (struct sockaddr_in6 *)ss;
        a->sin6_family = AF_INET6;
        a->sin6_port = htons(port);
        inet_pton(AF_INET6, ip, &a->sin6_addr);
        *len = sizeof *a;
    } else {
        struct sockaddr_in *a = (struct sockaddr_in *)ss;
        a->sin_family = AF_INET;
        a->sin_port = htons(port);
        inet_pton(AF_INET, ip, &a->sin_addr);
        *len = sizeof *a;
    }
}

static int port_of(const struct sockaddr_storage *ss) {
    return ntohs(ss->ss_family == AF_INET6 ? ((const struct sockaddr_in6 *)ss)->sin6_port : ((const struct sockaddr_in *)ss)->sin_port);
}

static const char *ip_of(const struct sockaddr_storage *ss, char *buf, size_t cap) {
    const void *at = ss->ss_family == AF_INET6 ? (const void *)&((const struct sockaddr_in6 *)ss)->sin6_addr : (const void *)&((const struct sockaddr_in *)ss)->sin_addr;
    return inet_ntop(ss->ss_family, at, buf, cap) ? buf : "?";
}

struct server {
    int listener;
    size_t got;
    int good;
};

static void *serve(void *arg) {
    struct server *s = arg;
    int c = accept(s->listener, NULL, NULL);
    if (c < 0) return NULL;
    unsigned char *buf = malloc(BULK);
    size_t at = 0;
    int good = 1;
    ssize_t n;
    while ((n = read(c, buf, 65536)) > 0) {
        for (ssize_t i = 0; i < n; i++)
            if (buf[i] != pattern(at + i, 1)) good = 0;
        at += n;
    }
    s->got = at;
    s->good = good;
    for (size_t i = 0; i < BULK; i++) buf[i] = pattern(i, 2);
    write_all(c, buf, BULK);
    free(buf);
    close(c);
    return NULL;
}

static void tcp_round(const char *ip, int family) {
    char what[160], seen[64];
    struct sockaddr_storage any, la, to, me;
    socklen_t al, ll = sizeof la, tl, ml = sizeof me;
    set_addr(&any, &al, family == AF_INET6 ? "::" : "0.0.0.0", 0);
    int l = socket(family, SOCK_STREAM, 0);
    snprintf(what, sizeof what, "listen for TCP to %s", ip);
    if (l < 0 || bind(l, (struct sockaddr *)&any, al) != 0 || listen(l, 4) != 0 || getsockname(l, (struct sockaddr *)&la, &ll) != 0) {
        check(0, what);
        return;
    }
    struct server s = {l, 0, 0};
    pthread_t t;
    pthread_create(&t, NULL, serve, &s);
    set_addr(&to, &tl, ip, port_of(&la));
    int c = socket(to.ss_family, SOCK_STREAM, 0);
    long t0 = now_ms();
    int ok = connect(c, (struct sockaddr *)&to, tl) == 0;
    snprintf(what, sizeof what, "TCP connect to %s", ip);
    check(ok, what);
    if (!ok) {
        close(c);
        return;
    }
    if (getsockname(c, (struct sockaddr *)&me, &ml) == 0 && strncmp(ip, "127.", 4) == 0) {
        snprintf(what, sizeof what, "TCP to %s comes from 127.0.0.1 (got %s)", ip, ip_of(&me, seen, sizeof seen));
        check(strcmp(seen, "127.0.0.1") == 0, what);
    }
    unsigned char *buf = malloc(BULK);
    for (size_t i = 0; i < BULK; i++) buf[i] = pattern(i, 1);
    ok = write_all(c, buf, BULK) == 0;
    shutdown(c, SHUT_WR);
    size_t at = 0;
    int good = 1;
    ssize_t n;
    while ((n = read(c, buf, BULK)) > 0) {
        for (ssize_t i = 0; i < n; i++)
            if (buf[i] != pattern(at + i, 2)) good = 0;
        at += n;
    }
    free(buf);
    pthread_join(t, NULL);
    snprintf(what, sizeof what, "TCP 1 MiB each way over %s in %ld ms", ip, now_ms() - t0);
    check(ok && s.got == BULK && s.good && at == BULK && good, what);
    close(c);
    close(l);
}

static void refused(const char *ip) {
    char what[96];
    struct sockaddr_storage to;
    socklen_t tl;
    set_addr(&to, &tl, ip, 1);
    int c = socket(to.ss_family, SOCK_STREAM, 0);
    long t0 = now_ms();
    int r = connect(c, (struct sockaddr *)&to, tl);
    snprintf(what, sizeof what, "a closed port on %s refuses at once", ip);
    check(r != 0 && errno == ECONNREFUSED && now_ms() - t0 < 1000, what);
    close(c);
}

static void udp_round(const char *ip) {
    char what[96], buf[16];
    int family = strchr(ip, ':') ? AF_INET6 : AF_INET;
    struct sockaddr_storage any, la, to, from;
    socklen_t al, ll = sizeof la, tl, fl = sizeof from;
    set_addr(&any, &al, family == AF_INET6 ? "::" : "0.0.0.0", 0);
    int r = socket(family, SOCK_DGRAM, 0);
    int s = socket(family, SOCK_DGRAM, 0);
    int ok = r >= 0 && s >= 0 && bind(r, (struct sockaddr *)&any, al) == 0 && getsockname(r, (struct sockaddr *)&la, &ll) == 0;
    set_addr(&to, &tl, ip, port_of(&la));
    ok = ok && sendto(s, "ping", 4, 0, (struct sockaddr *)&to, tl) == 4;
    struct pollfd p = {r, POLLIN, 0};
    ok = ok && poll(&p, 1, 2000) == 1 && recvfrom(r, buf, sizeof buf, 0, (struct sockaddr *)&from, &fl) == 4 && memcmp(buf, "ping", 4) == 0;
    ok = ok && sendto(r, "pong", 4, 0, (struct sockaddr *)&from, fl) == 4;
    p.fd = s;
    ok = ok && poll(&p, 1, 2000) == 1 && recv(s, buf, sizeof buf, 0) == 4 && memcmp(buf, "pong", 4) == 0;
    snprintf(what, sizeof what, "UDP to %s and back", ip);
    check(ok, what);
    close(r);
    close(s);
}

static int listen_on(const char *ip, int port) {
    struct sockaddr_storage a;
    socklen_t al;
    int one = 1;
    set_addr(&a, &al, ip, port);
    int l = socket(a.ss_family, SOCK_STREAM, 0);
    if (a.ss_family == AF_INET6) setsockopt(l, IPPROTO_IPV6, IPV6_V6ONLY, &one, sizeof one);
    if (l < 0 || bind(l, (struct sockaddr *)&a, al) != 0 || listen(l, 4) != 0) {
        int e = errno;
        close(l);
        errno = e;
        return -1;
    }
    return l;
}

static int reaches(const char *ip, int port, int listener) {
    struct sockaddr_storage to;
    socklen_t tl;
    set_addr(&to, &tl, ip, port);
    int c = socket(to.ss_family, SOCK_STREAM, 0);
    int ok = connect(c, (struct sockaddr *)&to, tl) == 0;
    struct pollfd p = {listener, POLLIN, 0};
    ok = ok && poll(&p, 1, 2000) == 1;
    int a = ok ? accept(listener, NULL, NULL) : -1;
    close(a);
    close(c);
    return a >= 0;
}

static void both_families(void) {
    int port = 20000 + getpid() % 20000;
    int six = listen_on("::1", port);
    int four = listen_on("127.0.0.1", port);
    check(six >= 0 && four >= 0, "an IPv6-only and an IPv4 listener share a port, as PostgreSQL's localhost does");
    if (six >= 0 && four >= 0) {
        check(reaches("::1", port, six) && reaches("127.0.0.1", port, four), "each takes only its own family");
        struct pollfd p[2] = {{six, POLLIN, 0}, {four, POLLIN, 0}};
        check(poll(p, 2, 0) == 0, "with nothing left over on the other");
    }
    close(six);
    close(four);
    int again = listen_on("127.0.0.1", port);
    check(again >= 0, "the port is free again once both close");
    check(listen_on("127.0.0.1", port) < 0 && errno == EADDRINUSE, "a second IPv4 listener on it is EADDRINUSE");
    close(again);
}

static void loopback(int argc, char **argv) {
    both_families();
    tcp_round("127.0.0.1", AF_INET);
    tcp_round("127.0.0.2", AF_INET);
    tcp_round("::1", AF_INET6);
    tcp_round("127.0.0.1", AF_INET6);
    refused("127.0.0.1");
    refused("::1");
    udp_round("127.0.0.1");
    udp_round("::1");
    for (int i = 2; i < argc; i++) {
        tcp_round(argv[i], strchr(argv[i], ':') ? AF_INET6 : AF_INET);
        udp_round(argv[i]);
    }
}

static void *kill_later(void *arg) {
    usleep(200000);
    kill(getpid(), (int)(long)arg);
    return NULL;
}

static void signals(void) {
    sigset_t m, pend;
    sigemptyset(&m);
    sigaddset(&m, SIGUSR1);
    sigaddset(&m, SIGUSR2);
    sigaddset(&m, SIGCHLD);
    sigaddset(&m, SIGRTMIN);
    sigprocmask(SIG_BLOCK, &m, NULL);
    int fd = signalfd(-1, &m, SFD_NONBLOCK | SFD_CLOEXEC);
    check(fd >= 0, "signalfd4 makes a descriptor");
    check((fcntl(fd, F_GETFD) & FD_CLOEXEC) && (fcntl(fd, F_GETFL) & O_NONBLOCK), "SFD_CLOEXEC and SFD_NONBLOCK");
    char link[64] = {0}, path[64];
    snprintf(path, sizeof path, "/proc/self/fd/%d", fd);
    check(readlink(path, link, sizeof link - 1) > 0 && strcmp(link, "anon_inode:[signalfd]") == 0, "the descriptor is anon_inode:[signalfd]");
    struct signalfd_siginfo si, two[2];
    check(read(fd, &si, sizeof si) < 0 && errno == EAGAIN, "nothing pending reads EAGAIN");
    check(read(fd, &si, 8) < 0 && errno == EINVAL, "a short buffer is EINVAL");
    check(syscall(SYS_signalfd4, -1, &m, 4, 0) < 0 && errno == EINVAL, "a wrong mask size is EINVAL");
    struct pollfd p = {fd, POLLIN, 0};
    check(poll(&p, 1, 0) == 0, "poll: not ready with nothing pending");
    kill(getpid(), SIGUSR1);
    check(poll(&p, 1, 1000) == 1 && (p.revents & POLLIN), "poll: ready once a blocked signal is pending");
    ssize_t n = read(fd, &si, sizeof si);
    check(n == sizeof si && si.ssi_signo == SIGUSR1 && si.ssi_code == SI_USER && si.ssi_pid == (uint32_t)getpid() && si.ssi_uid == getuid(), "read gives a signalfd_siginfo for kill");
    sigpending(&pend);
    check(!sigismember(&pend, SIGUSR1), "the read took the signal");

    int ep = epoll_create1(EPOLL_CLOEXEC);
    struct epoll_event ev = {.events = EPOLLIN, .data.u32 = 7}, got;
    epoll_ctl(ep, EPOLL_CTL_ADD, fd, &ev);
    check(epoll_wait(ep, &got, 1, 0) == 0, "epoll: not ready with nothing pending");
    kill(getpid(), SIGUSR2);
    check(epoll_wait(ep, &got, 1, 1000) == 1 && got.data.u32 == 7 && (got.events & EPOLLIN), "epoll: ready once a blocked signal is pending");
    n = read(fd, &si, sizeof si);
    check(n == sizeof si && si.ssi_signo == SIGUSR2, "epoll then read");

    kill(getpid(), SIGUSR2);
    kill(getpid(), SIGUSR1);
    n = read(fd, two, sizeof two);
    check(n == sizeof two && two[0].ssi_signo == SIGUSR1 && two[1].ssi_signo == SIGUSR2, "one read takes two signals in order");

    timer_t tid;
    struct sigevent sev = {.sigev_notify = SIGEV_SIGNAL, .sigev_signo = SIGRTMIN, .sigev_value.sival_int = 4242};
    struct itimerspec its = {{0, 0}, {0, 10000000}};
    int ok = timer_create(CLOCK_MONOTONIC, &sev, &tid) == 0 && timer_settime(tid, 0, &its, NULL) == 0;
    ok = ok && poll(&p, 1, 2000) == 1;
    n = read(fd, &si, sizeof si);
    check(ok && n == sizeof si && si.ssi_signo == (uint32_t)SIGRTMIN && si.ssi_code == SI_TIMER && si.ssi_int == 4242, "a POSIX timer's value arrives");
    timer_delete(tid);

    fcntl(fd, F_SETFL, 0);
    pid_t c = fork();
    if (c == 0) _exit(5);
    n = read(fd, &si, sizeof si);
    check(n == sizeof si && si.ssi_signo == SIGCHLD && si.ssi_pid == (uint32_t)c && si.ssi_code == CLD_EXITED && si.ssi_status == 5, "a blocking read gets SIGCHLD with the status");
    waitpid(c, NULL, 0);

    pthread_t t;
    pthread_create(&t, NULL, kill_later, (void *)(long)SIGUSR1);
    long t0 = now_ms();
    n = read(fd, &si, sizeof si);
    check(n == sizeof si && si.ssi_signo == SIGUSR1 && now_ms() - t0 < 2000, "a blocked read wakes for a signal sent later by a thread");
    pthread_join(t, NULL);

    sigset_t only;
    sigemptyset(&only);
    sigaddset(&only, SIGUSR2);
    check(signalfd(fd, &only, SFD_NONBLOCK) == fd, "signalfd changes the mask of an existing descriptor");
    fcntl(fd, F_SETFL, O_NONBLOCK);
    kill(getpid(), SIGUSR1);
    check(read(fd, &si, sizeof si) < 0 && errno == EAGAIN, "a signal outside the mask is not read");
    sigpending(&pend);
    check(sigismember(&pend, SIGUSR1), "and it stays pending");
    struct timespec zero = {0, 0};
    check(sigtimedwait(&m, NULL, &zero) == SIGUSR1, "sigtimedwait still takes it");
    check(signalfd(ep, &m, 0) < 0 && errno == EINVAL, "signalfd on another kind of descriptor is EINVAL");
    close(ep);
    close(fd);
}

static void directories(void) {
    struct stat st;
    char base[512], now[512], want[600], buf[64];
    const char *home = getenv("HOME");
    check(home && chdir(home) == 0 && getcwd(base, sizeof base) != NULL, "chdir to $HOME");
    check(mkdir("kgcwd", 0755) == 0 && mkdir("kgcwd/a", 0755) == 0 && mkdir("kgcwd/a/b", 0755) == 0, "mkdir with relative paths");
    check(chdir("kgcwd") == 0, "relative chdir");
    check(chdir("a/b") == 0, "relative chdir two levels down");
    snprintf(want, sizeof want, "%s/kgcwd/a/b", base);
    check(getcwd(now, sizeof now) && strcmp(now, want) == 0, "getcwd after relative chdirs");
    check(stat("../b", &st) == 0 && S_ISDIR(st.st_mode), "stat relative to the new directory");
    check(chdir("..") == 0 && chdir("../..") == 0 && getcwd(now, sizeof now) && strcmp(now, base) == 0, "chdir .. back home");
    int d = open("kgcwd/a", O_RDONLY | O_DIRECTORY);
    snprintf(want, sizeof want, "%s/kgcwd/a", base);
    check(d >= 0 && fchdir(d) == 0 && getcwd(now, sizeof now) && strcmp(now, want) == 0, "fchdir");
    check(chdir("b") == 0 && chdir(base) == 0, "relative chdir after fchdir");
    check(mkdirat(d, "c", 0755) == 0, "mkdirat");
    int f = openat(d, "c/file", O_CREAT | O_WRONLY, 0644);
    check(f >= 0 && write(f, "x", 1) == 1, "openat");
    close(f);
    check(fstatat(d, "c/file", &st, 0) == 0 && st.st_size == 1, "fstatat");
    check(faccessat(d, "c/file", R_OK | W_OK, 0) == 0, "faccessat");
    check(fchmodat(d, "c/file", 0600, 0) == 0, "fchmodat");
    check(utimensat(d, "c/file", NULL, 0) == 0, "utimensat");
    check(symlinkat("file", d, "c/link") == 0 && readlinkat(d, "c/link", buf, sizeof buf) == 4, "symlinkat and readlinkat");
    check(renameat(d, "c/file", d, "c/moved") == 0 && fstatat(d, "c/moved", &st, 0) == 0, "renameat");
    check(linkat(d, "c/moved", d, "c/hard", 0) == 0, "linkat");
    check(unlinkat(d, "c/link", 0) == 0 && unlinkat(d, "c/hard", 0) == 0 && unlinkat(d, "c/moved", 0) == 0 && unlinkat(d, "c", AT_REMOVEDIR) == 0, "unlinkat");
    close(d);
    check(mkdir("kgcwd/shut", 0755) == 0 && chmod("kgcwd/shut", 0644) == 0, "a directory without search permission");
    if (getuid() != 0) {
        check(chdir("kgcwd/shut") < 0 && errno == EACCES, "chdir needs search permission");
        int s = open("kgcwd/shut", O_RDONLY | O_DIRECTORY);
        check(s >= 0 && fchdir(s) < 0 && errno == EACCES, "fchdir needs search permission");
        close(s);
    }
    check(rmdir("kgcwd/shut") == 0 && rmdir("kgcwd/a/b") == 0 && rmdir("kgcwd/a") == 0 && rmdir("kgcwd") == 0, "clean up");
}

static int mkdir_p(const char *path) {
    char part[512];
    struct stat st;
    for (const char *at = path + 1;; at++) {
        if (*at != '/' && *at != 0) continue;
        snprintf(part, sizeof part, "%.*s", (int)(at - path), path);
        if (stat(part, &st) != 0) {
            if (errno != ENOENT || mkdir(part, 0700) != 0) return -1;
        } else if (!S_ISDIR(st.st_mode)) {
            errno = ENOTDIR;
            return -1;
        }
        if (*at == 0) return 0;
    }
}

static void home_parents(void) {
    struct stat st;
    char path[512], now[512];
    const char *home = getenv("HOME");
    check(stat("/home", &st) == 0 && S_ISDIR(st.st_mode), "stat /home");
    check(lstat("/home", &st) == 0 && access("/home", F_OK) == 0 && access("/home", X_OK) == 0, "lstat and access on /home");
    check(mkdir("/home", 0755) < 0 && errno == EEXIST, "mkdir /home is EEXIST");
    errno = 0;
    check(opendir("/home") == NULL && errno == EACCES, "/home still cannot be listed");
    check(open("/home/kg-beside", O_CREAT | O_WRONLY, 0644) < 0 && errno == EACCES, "nothing can be made beside the home folder");
    check(stat("/root", &st) < 0 && errno == EACCES, "other folders stay closed");
    check(access("/home", R_OK) < 0 && errno == EACCES, "/home is not readable");
    snprintf(path, sizeof path, "%s/kghome/data/base", home);
    check(mkdir_p(path) == 0 && stat(path, &st) == 0, "mkdir -p through /home with an absolute path");
    check(chdir("/home") == 0 && getcwd(now, sizeof now) && strcmp(now, "/home") == 0, "chdir /home");
    check(chdir(home + 6) == 0 && chdir("kghome/data") == 0, "relative chdir from /home into the home folder");
    snprintf(path, sizeof path, "%s/kghome/data/base", home);
    rmdir(path);
    snprintf(path, sizeof path, "%s/kghome/data", home);
    rmdir(path);
    snprintf(path, sizeof path, "%s/kghome", home);
    check(chdir(home) == 0 && rmdir(path) == 0, "clean up");
}

static volatile int stop;
static int word;
static long counts[16];
static long long_took[2];

static void *churn(void *arg) {
    long k = (long)arg;
    unsigned r = 12345 + k * 7919;
    int ep = epoll_create1(0);
    struct epoll_event e;
    while (!stop) {
        r = r * 1103515245 + 12345;
        struct timespec ts = {0, (r >> 8) % 2000000};
        switch ((r >> 4) % 3) {
        case 0:
            syscall(SYS_futex, &word, FUTEX_WAIT_PRIVATE, 0, &ts, NULL, 0);
            break;
        case 1:
            epoll_wait(ep, &e, 1, (r >> 12) % 3);
            break;
        default:
            nanosleep(&ts, NULL);
        }
        counts[k]++;
    }
    close(ep);
    return NULL;
}

static void *long_wait(void *arg) {
    long kind = (long)arg;
    int seconds = (int)(kind >> 8);
    long t0 = now_ms();
    if ((kind & 1) == 0) {
        int ep = epoll_create1(0);
        struct epoll_event e;
        epoll_wait(ep, &e, 1, seconds * 1000);
        close(ep);
    } else {
        struct timespec ts = {seconds, 0};
        while (nanosleep(&ts, &ts) != 0 && errno == EINTR) {
        }
    }
    long_took[kind & 1] = now_ms() - t0;
    return NULL;
}

static void timers(int seconds, int threads) {
    pthread_t t[16], w[2];
    if (threads > 16) threads = 16;
    for (long i = 0; i < threads; i++) pthread_create(&t[i], NULL, churn, (void *)i);
    for (long i = 0; i < 2; i++) pthread_create(&w[i], NULL, long_wait, (void *)((long)seconds << 8 | i));
    struct timespec ts = {seconds, 0};
    long t0 = now_ms();
    long r = syscall(SYS_futex, &word, FUTEX_WAIT_PRIVATE, 0, &ts, NULL, 0);
    int e = errno;
    long took = now_ms() - t0;
    for (int i = 0; i < 2; i++) pthread_join(w[i], NULL);
    stop = 1;
    long total = 0;
    for (int i = 0; i < threads; i++) {
        pthread_join(t[i], NULL);
        total += counts[i];
    }
    long ms = seconds * 1000L;
    printf("futex %ld ms, epoll %ld ms, nanosleep %ld ms, %ld short waits on %d threads\n", took, long_took[0], long_took[1], total, threads);
    errno = e;
    check(r < 0 && e == ETIMEDOUT && took >= ms - 20 && took < ms + 3000, "a long futex wait ends on time");
    check(long_took[0] >= ms - 20 && long_took[0] < ms + 3000, "a long epoll_wait ends on time");
    check(long_took[1] >= ms - 20 && long_took[1] < ms + 3000, "a long nanosleep ends on time");
    check(total > threads * 100, "short waits kept going");
}

static int report(int code) {
    char cwd[256] = "?";
    getcwd(cwd, sizeof cwd);
    printf("pid=%d cwd=%s\n", getpid(), cwd);
    fflush(stdout);
    fprintf(stderr, "err-line\n");
    if (fcntl(5, F_GETFD) >= 0) write(5, "fd5\n", 4);
    return code;
}

static pid_t run_sh(const char *line, char *out, size_t cap, char *five, size_t five_cap, int *status) {
    int o[2], f[2];
    pipe(o);
    pipe(f);
    pid_t c = fork();
    if (c == 0) {
        close(o[0]);
        close(f[0]);
        int nul = open("/dev/null", O_WRONLY);
        dup2(o[1], 1);
        dup2(nul, 2);
        dup2(f[1], 5);
        execl("/bin/sh", "sh", "-c", line, (char *)NULL);
        _exit(99);
    }
    close(o[1]);
    close(f[1]);
    read_all(o[0], out, cap);
    read_all(f[0], five, five_cap);
    close(o[0]);
    close(f[0]);
    waitpid(c, status, 0);
    return c;
}

static void execs(void) {
    char out[1024], five[64], want[64], log[1024] = {0};
    int status;
    pid_t c = run_sh("exec ckgaps.app report 7", out, sizeof out, five, sizeof five, &status);
    snprintf(want, sizeof want, "pid=%d ", c);
    printf("exec: %s", out);
    check(strstr(out, want) != NULL, "exec keeps the shell's process id");
    check(strcmp(five, "fd5\n") == 0, "exec keeps the shell's descriptors");
    check(WIFEXITED(status) && WEXITSTATUS(status) == 7, "exec gives the command's exit status");

    unlink("/tmp/kgexec.log");
    c = run_sh("exec 'ckgaps.app' report 3 < /dev/null >> /tmp/kgexec.log 2>&1", out, sizeof out, five, sizeof five, &status);
    int lf = open("/tmp/kgexec.log", O_RDONLY);
    if (lf >= 0) {
        read_all(lf, log, sizeof log);
        close(lf);
    }
    snprintf(want, sizeof want, "pid=%d ", c);
    check(out[0] == 0 && strstr(log, want) && strstr(log, "err-line"), "exec with < >> and 2>&1 as pg_ctl writes it");
    check(WIFEXITED(status) && WEXITSTATUS(status) == 3, "and the status");
    unlink("/tmp/kgexec.log");

    run_sh("cd /tmp && exec ckgaps.app report 0", out, sizeof out, five, sizeof five, &status);
    check(strstr(out, "cwd=/tmp\n") != NULL && WIFEXITED(status) && WEXITSTATUS(status) == 0, "exec after cd keeps the directory");

    run_sh("exec echo builtin-ok", out, sizeof out, five, sizeof five, &status);
    check(strcmp(out, "builtin-ok\n") == 0 && WIFEXITED(status) && WEXITSTATUS(status) == 0, "exec of a shell command");

    run_sh("exec 2>&1; ckgaps.app report 0", out, sizeof out, five, sizeof five, &status);
    check(strstr(out, "err-line") != NULL && WIFEXITED(status) && WEXITSTATUS(status) == 0, "exec with only redirections");

    run_sh("exec /nonexistent/kgnone", out, sizeof out, five, sizeof five, &status);
    check(WIFEXITED(status) && WEXITSTATUS(status) == 127, "exec of a missing program is 127");

    run_sh("cd /; (cd /tmp; echo in; ckgaps.app report 0) > /tmp/kggroup; pwd; cat /tmp/kggroup; rm /tmp/kggroup", out, sizeof out, five, sizeof five, &status);
    check(strncmp(out, "/\n", 2) == 0 && strstr(out, "cwd=/tmp\n") && strstr(out, "in\n"), "( list ) > file keeps cd inside and sends output to the file");
    run_sh("(exit 3); echo \"status $?\"", out, sizeof out, five, sizeof five, &status);
    check(strcmp(out, "status 3\n") == 0, "exit inside ( ) leaves only the group");

    int in[2], o[2];
    pipe(in);
    pipe(o);
    pid_t sh = fork();
    if (sh == 0) {
        close(in[1]);
        close(o[0]);
        dup2(in[0], 0);
        dup2(o[1], 1);
        execl("/bin/sh", "sh", "-c", "exec /bin/sh -s unix:cmd", (char *)NULL);
        _exit(99);
    }
    close(in[0]);
    close(o[1]);
    const char *cmd = "(echo from-sh\n) </dev/null; echo \"\004\"\n";
    write(in[1], cmd, strlen(cmd));
    size_t n = 0;
    long end = now_ms() + 10000;
    struct pollfd p = {o[0], POLLIN, 0};
    while (n < sizeof out - 1 && !memchr(out, 4, n) && now_ms() < end) {
        if (poll(&p, 1, 100) <= 0) continue;
        ssize_t r = read(o[0], out + n, sizeof out - 1 - n);
        if (r <= 0) break;
        n += r;
    }
    out[n] = 0;
    if (strcmp(out, "from-sh\n\004\n") != 0) {
        printf("os:cmd got:");
        for (size_t k = 0; k < n; k++) printf(" %02x", (unsigned char)out[k]);
        printf("\n");
    }
    check(strcmp(out, "from-sh\n\004\n") == 0, "exec /bin/sh -s answers the way Erlang's os:cmd asks, before its input ends");
    close(in[1]);
    read_all(o[0], out, sizeof out);
    close(o[0]);
    waitpid(sh, &status, 0);
    check(out[0] == 0 && WIFEXITED(status) && WEXITSTATUS(status) == 0, "and ends quietly when its input closes");
}

static size_t got;
static char seen[16384];

static int expect(int fd, const char *want, int ms) {
    long end = now_ms() + ms;
    for (;;) {
        seen[got] = 0;
        if (strstr(seen, want)) return 1;
        long left = end - now_ms();
        if (left <= 0) return 0;
        struct pollfd p = {fd, POLLIN, 0};
        if (poll(&p, 1, (int)left) <= 0) continue;
        if (got + 1 >= sizeof seen) {
            memmove(seen, seen + sizeof seen / 2, sizeof seen / 2);
            got -= sizeof seen / 2;
        }
        ssize_t n = read(fd, seen + got, sizeof seen - 1 - got);
        if (n <= 0) return 0;
        got += n;
    }
}

static void long_line(int len) {
    char name[64], want[32];
    int m = posix_openpt(O_RDWR | O_NOCTTY);
    int ok = m >= 0 && grantpt(m) == 0 && unlockpt(m) == 0 && ptsname_r(m, name, sizeof name) == 0;
    check(ok, "a pty for the shell");
    if (!ok) return;
    pid_t pid = fork();
    if (pid == 0) {
        close(m);
        setsid();
        int s = open(name, O_RDWR);
        if (s < 0 || ioctl(s, TIOCSCTTY, 0) != 0) _exit(90);
        dup2(s, 0);
        dup2(s, 1);
        dup2(s, 2);
        if (s > 2) close(s);
        execl("/bin/sh", "sh", (char *)NULL);
        _exit(91);
    }
    got = 0;
    check(expect(m, "Type help", 5000), "the shell starts on the pty");
    char *line = malloc(len + 32);
    int n = sprintf(line, "echo ");
    memset(line + n, 'x', len);
    n += len;
    n += sprintf(line + n, " | wc -c\r");
    for (int at = 0; at < n; at += 256) {
        write_all(m, line + at, n - at < 256 ? n - at : 256);
        expect(m, "\x01", 20);
    }
    free(line);
    snprintf(want, sizeof want, "%d\r\n", len + 1);
    check(expect(m, want, 10000), "a long line through the pty");
    write(m, "\x04", 1);
    int status;
    waitpid(pid, &status, 0);
    close(m);
}

static int fill(const char *path, int mib) {
    int fd = open(path, O_CREAT | O_TRUNC | O_WRONLY, 0644);
    char *buf = malloc(1 << 20);
    if (fd < 0 || !buf) {
        printf("fill: %s: %s\n", path, strerror(errno));
        return 1;
    }
    memset(buf, 'k', 1 << 20);
    for (int i = 0; i < mib; i++) {
        if (write_all(fd, buf, 1 << 20) != 0) {
            printf("fill: stopped after %d MiB: %s\n", i, strerror(errno));
            return 1;
        }
    }
    close(fd);
    free(buf);
    printf("fill: wrote %d MiB\n", mib);
    return 0;
}

int main(int argc, char **argv) {
    const char *mode = argc > 1 ? argv[1] : "";
    if (strcmp(mode, "report") == 0) return report(argc > 2 ? atoi(argv[2]) : 0);
    if (strcmp(mode, "fill") == 0 && argc > 3) return fill(argv[2], atoi(argv[3]));
    if (strcmp(mode, "loop") == 0) {
        loopback(argc, argv);
    } else if (strcmp(mode, "signalfd") == 0) {
        signals();
    } else if (strcmp(mode, "cwd") == 0) {
        directories();
    } else if (strcmp(mode, "home") == 0) {
        home_parents();
    } else if (strcmp(mode, "timers") == 0) {
        timers(argc > 2 ? atoi(argv[2]) : 41, argc > 3 ? atoi(argv[3]) : 6);
    } else if (strcmp(mode, "exec") == 0) {
        execs();
    } else if (strcmp(mode, "line") == 0) {
        long_line(argc > 2 ? atoi(argv[2]) : 3000);
    } else {
        printf("usage: ckgaps loop [address...] | signalfd | cwd | home | timers [seconds] [threads] | exec | line [length] | fill PATH MIB\n");
        return 2;
    }
    if (failures) {
        printf("ckgaps %s: %d failed\n", mode, failures);
        return 1;
    }
    printf("ckgaps %s: all ok\n", mode);
    return 0;
}
