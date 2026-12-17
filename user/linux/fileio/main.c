#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <netinet/in.h>
#include <poll.h>
#include <pthread.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/inotify.h>
#include <sys/ioctl.h>
#include <sys/sendfile.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/uio.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#ifndef FALLOC_FL_COLLAPSE_RANGE
#define FALLOC_FL_COLLAPSE_RANGE 0x08
#endif
#ifndef FALLOC_FL_ZERO_RANGE
#define FALLOC_FL_ZERO_RANGE 0x10
#endif

/* Bramble's own run call, not a Linux number: src/syscall.rs:417 maps 1024 to
   Call::BrambleRun on both architectures, and <sys/syscall.h> has no name for it. Named
   here so the call says what it asks for instead of leaving a bare 1024 among SYS_ names. */
#ifndef SYS_BRAMBLE_RUN
#define SYS_BRAMBLE_RUN 1024
#endif

#define BIG (300 * 1024)
#define EVENTS 64

struct ev {
    int wd;
    unsigned mask;
    unsigned cookie;
    char name[64];
};

static int failures;
static const char *kind = "ram";
static char base[200];
static char watched[256];
static unsigned char pattern[BIG];

static void check(int ok, const char *what) {
    if (ok) {
        printf("ok %s\n", what);
    } else {
        printf("BAD %s (errno %d %s)\n", what, errno, strerror(errno));
        failures++;
    }
}

static int errno_is(long r, int e) {
    return r == -1 && errno == e;
}

static const char *at(const char *name) {
    static char bufs[8][320];
    static int next;
    char *out = bufs[next++ % 8];
    snprintf(out, 320, "%s/%s", base, name);
    return out;
}

static const char *in_w(const char *name) {
    static char bufs[8][320];
    static int next;
    char *out = bufs[next++ % 8];
    snprintf(out, 320, "%s/%s", watched, name);
    return out;
}

static void fill(unsigned char *p, size_t n, unsigned seed) {
    for (size_t i = 0; i < n; i++) p[i] = (unsigned char)((i * 31 + (i >> 8) * 7 + seed) & 0xff);
}

static int put_file(const char *path, const void *data, size_t n) {
    int fd = open(path, O_CREAT | O_WRONLY | O_TRUNC, 0644);
    if (fd < 0) return -1;
    ssize_t w = write(fd, data, n);
    close(fd);
    return w == (ssize_t)n ? 0 : -1;
}

static ssize_t get_file(const char *path, void *data, size_t n) {
    int fd = open(path, O_RDONLY);
    if (fd < 0) return -1;
    size_t done = 0;
    while (done < n) {
        ssize_t r = read(fd, (char *)data + done, n - done);
        if (r <= 0) break;
        done += r;
    }
    close(fd);
    return done;
}

static off_t size_of(const char *path) {
    struct stat st;
    return stat(path, &st) == 0 ? st.st_size : -1;
}

static int drain(int fd, struct ev *out, int max) {
    char buf[8192] __attribute__((aligned(__alignof__(struct inotify_event))));
    int n = 0;
    for (;;) {
        ssize_t got = read(fd, buf, sizeof buf);
        if (got <= 0) break;
        for (char *p = buf; p < buf + got;) {
            struct inotify_event *e = (struct inotify_event *)p;
            if (n < max) {
                out[n].wd = e->wd;
                out[n].mask = e->mask;
                out[n].cookie = e->cookie;
                snprintf(out[n].name, sizeof out[n].name, "%s", e->len ? e->name : "");
                n++;
            }
            p += sizeof *e + e->len;
        }
    }
    return n;
}

static void show(struct ev *e, int n) {
    for (int i = 0; i < n; i++) printf("   event wd %d mask %#x cookie %u name '%s'\n", e[i].wd, e[i].mask, e[i].cookie, e[i].name);
}

static int find(struct ev *e, int n, int from, int wd, unsigned mask, const char *name) {
    for (int i = from; i < n; i++)
        if (e[i].wd == wd && e[i].mask == mask && strcmp(e[i].name, name) == 0) return i;
    return -1;
}

struct want {
    int wd;
    unsigned mask;
    const char *name;
};

static int in_order(struct ev *e, int n, const struct want *w, int count) {
    int from = 0;
    for (int i = 0; i < count; i++) {
        int k = find(e, n, from, w[i].wd, w[i].mask, w[i].name);
        if (k < 0) {
            printf("   missing wd %d mask %#x name '%s'\n", w[i].wd, w[i].mask, w[i].name);
            show(e, n);
            return 0;
        }
        from = k + 1;
    }
    return 1;
}

static long ms_since(const struct timespec *a) {
    struct timespec b;
    clock_gettime(CLOCK_MONOTONIC, &b);
    return (b.tv_sec - a->tv_sec) * 1000 + (b.tv_nsec - a->tv_nsec) / 1000000;
}

static void *late_create(void *arg) {
    struct timespec pause = {0, 200000000};
    nanosleep(&pause, NULL);
    int fd = open((const char *)arg, O_CREAT | O_WRONLY, 0644);
    if (fd >= 0) close(fd);
    return NULL;
}

static long shell(const char *line) {
    char out[2048];
    int status = -1;
    long n = syscall(SYS_BRAMBLE_RUN, line, strlen(line), out, sizeof out - 1, &status);
    if (n > 0) {
        out[n < (long)sizeof out - 1 ? n : (long)sizeof out - 1] = 0;
        if (status != 0) printf("   shell said: %s\n", out);
    }
    return status;
}

static void inotify_errors(void) {
    int pfd[2];
    pipe(pfd);
    check(errno_is(inotify_init1(0x1234), EINVAL), "inotify_init1 refuses unknown flags");
    int fd = inotify_init1(IN_NONBLOCK | IN_CLOEXEC);
    check(fd >= 0 && (fcntl(fd, F_GETFD) & FD_CLOEXEC), "inotify_init1 with IN_CLOEXEC");
    check(errno_is(inotify_add_watch(99, base, IN_ALL_EVENTS), EBADF), "inotify_add_watch on a closed descriptor says EBADF");
    check(errno_is(inotify_add_watch(pfd[0], base, IN_ALL_EVENTS), EINVAL), "inotify_add_watch on a pipe says EINVAL");
    check(errno_is(inotify_add_watch(fd, base, 0), EINVAL), "inotify_add_watch with no events says EINVAL");
    check(errno_is(inotify_add_watch(fd, at("no-such-file"), IN_ALL_EVENTS), ENOENT), "inotify_add_watch of a missing path says ENOENT");
    put_file(at("plain"), "x", 1);
    check(errno_is(inotify_add_watch(fd, at("plain"), IN_ALL_EVENTS | IN_ONLYDIR), ENOTDIR), "IN_ONLYDIR on a file says ENOTDIR");
    check(errno_is(inotify_add_watch(fd, base, IN_MODIFY | IN_MASK_ADD | IN_MASK_CREATE), EINVAL), "IN_MASK_ADD with IN_MASK_CREATE says EINVAL");
    check(errno_is(inotify_rm_watch(fd, 12345), EINVAL), "inotify_rm_watch of an unknown watch says EINVAL");
    char buf[64];
    check(errno_is(read(fd, buf, sizeof buf), EAGAIN), "an empty non-blocking inotify read says EAGAIN");
    check(errno_is(write(fd, buf, 8), EINVAL), "writing to an inotify descriptor says EINVAL");
    int wd = inotify_add_watch(fd, base, IN_CREATE);
    check(wd > 0 && inotify_add_watch(fd, base, IN_DELETE) == wd, "watching the same folder twice gives the same descriptor");
    check(errno_is(inotify_add_watch(fd, base, IN_DELETE | IN_MASK_CREATE), EEXIST), "IN_MASK_CREATE on an existing watch says EEXIST");
    struct ev e[EVENTS];
    check(inotify_rm_watch(fd, wd) == 0 && drain(fd, e, EVENTS) == 1 && e[0].mask == IN_IGNORED && e[0].wd == wd, "inotify_rm_watch queues IN_IGNORED");
    check(errno_is(inotify_rm_watch(fd, wd), EINVAL), "a removed watch cannot be removed again");
    unlink(at("plain"));
    close(fd);
    close(pfd[0]);
    close(pfd[1]);
}

static void inotify_folder(void) {
    struct ev e[EVENTS];
    char buf[64];
    int fd = inotify_init1(IN_NONBLOCK);
    int wd = inotify_add_watch(fd, watched, IN_ALL_EVENTS);
    check(wd > 0, "watch a folder for all events");
    struct pollfd p = {.fd = fd, .events = POLLIN};
    check(poll(&p, 1, 0) == 0, "poll says nothing is ready before a change");
    int f = open(in_w("a"), O_CREAT | O_WRONLY | O_TRUNC, 0644);
    write(f, "hello", 5);
    close(f);
    check(poll(&p, 1, 0) == 1 && (p.revents & POLLIN), "poll sees a queued event");
    int queued = -1;
    check(ioctl(fd, FIONREAD, &queued) == 0 && queued >= 4 * 32, "FIONREAD counts the queued bytes");
    check(errno_is(read(fd, buf, 10), EINVAL), "a read too small for one event says EINVAL");
    int n = drain(fd, e, EVENTS);
    struct want create[] = {{wd, IN_CREATE, "a"}, {wd, IN_OPEN, "a"}, {wd, IN_MODIFY, "a"}, {wd, IN_CLOSE_WRITE, "a"}};
    check(in_order(e, n, create, 4), "create, write and close give CREATE, OPEN, MODIFY, CLOSE_WRITE");
    check(find(e, n, 0, wd, IN_MODIFY, "a") >= 0 && find(e, n, find(e, n, 0, wd, IN_MODIFY, "a") + 1, wd, IN_MODIFY, "a") < 0, "an unread repeat of the same event is merged");
    f = open(in_w("a"), O_RDONLY);
    read(f, buf, sizeof buf);
    close(f);
    n = drain(fd, e, EVENTS);
    struct want look[] = {{wd, IN_OPEN, "a"}, {wd, IN_ACCESS, "a"}, {wd, IN_CLOSE_NOWRITE, "a"}};
    check(in_order(e, n, look, 3), "reading gives OPEN, ACCESS, CLOSE_NOWRITE");
    mkdir(in_w("d"), 0755);
    n = drain(fd, e, EVENTS);
    check(find(e, n, 0, wd, IN_CREATE | IN_ISDIR, "d") >= 0, "mkdir gives CREATE with IN_ISDIR");
    rename(in_w("a"), in_w("b"));
    n = drain(fd, e, EVENTS);
    int from = find(e, n, 0, wd, IN_MOVED_FROM, "a"), to = find(e, n, 0, wd, IN_MOVED_TO, "b");
    check(from >= 0 && to == from + 1 && e[from].cookie != 0 && e[from].cookie == e[to].cookie, "rename gives MOVED_FROM and MOVED_TO with one cookie");
    utimensat(AT_FDCWD, in_w("b"), NULL, 0);
    n = drain(fd, e, EVENTS);
    check(find(e, n, 0, wd, IN_ATTRIB, "b") >= 0, "utimensat gives ATTRIB");
    chmod(in_w("b"), 0600);
    n = drain(fd, e, EVENTS);
    check(find(e, n, 0, wd, IN_ATTRIB, "b") >= 0, "chmod gives ATTRIB");
    truncate(in_w("b"), 2);
    n = drain(fd, e, EVENTS);
    check(find(e, n, 0, wd, IN_MODIFY, "b") >= 0, "truncate gives MODIFY");
    unlink(in_w("b"));
    rmdir(in_w("d"));
    n = drain(fd, e, EVENTS);
    struct want gone[] = {{wd, IN_DELETE, "b"}, {wd, IN_DELETE | IN_ISDIR, "d"}};
    check(in_order(e, n, gone, 2), "unlink and rmdir give DELETE");
    int ep = epoll_create1(0);
    struct epoll_event ev = {.events = EPOLLIN, .data.u64 = 77}, got[4];
    check(epoll_ctl(ep, EPOLL_CTL_ADD, fd, &ev) == 0 && epoll_wait(ep, got, 4, 0) == 0, "epoll takes an inotify descriptor");
    put_file(in_w("c"), "c", 1);
    check(epoll_wait(ep, got, 4, 0) == 1 && got[0].data.u64 == 77 && (got[0].events & EPOLLIN), "epoll sees inotify events");
    drain(fd, e, EVENTS);
    unlink(in_w("c"));
    drain(fd, e, EVENTS);
    close(ep);
    close(fd);
}

static void inotify_self(void) {
    struct ev e[EVENTS];
    int fd = inotify_init1(IN_NONBLOCK);
    int wd = inotify_add_watch(fd, watched, IN_ALL_EVENTS);
    put_file(in_w("f"), "f", 1);
    int wf = inotify_add_watch(fd, in_w("f"), IN_ALL_EVENTS);
    drain(fd, e, EVENTS);
    int f = open(in_w("f"), O_WRONLY);
    write(f, "more", 4);
    close(f);
    int n = drain(fd, e, EVENTS);
    struct want both[] = {{wf, IN_OPEN, ""}, {wd, IN_OPEN, "f"}, {wf, IN_MODIFY, ""}, {wd, IN_MODIFY, "f"}, {wf, IN_CLOSE_WRITE, ""}, {wd, IN_CLOSE_WRITE, "f"}};
    check(in_order(e, n, both, 6), "a watched file and its folder both see a write");
    rename(in_w("f"), in_w("g"));
    n = drain(fd, e, EVENTS);
    check(find(e, n, 0, wf, IN_MOVE_SELF, "") >= 0, "renaming a watched file gives MOVE_SELF");
    unlink(in_w("g"));
    n = drain(fd, e, EVENTS);
    struct want del[] = {{wf, IN_DELETE_SELF, ""}, {wf, IN_IGNORED, ""}, {wd, IN_DELETE, "g"}};
    check(in_order(e, n, del, 3), "removing a watched file gives DELETE_SELF then IN_IGNORED");
    mkdir(in_w("sub"), 0755);
    int ws = inotify_add_watch(fd, in_w("sub"), IN_ALL_EVENTS);
    put_file(in_w("sub/x"), "x", 1);
    unlink(in_w("sub/x"));
    rmdir(in_w("sub"));
    n = drain(fd, e, EVENTS);
    struct want sub[] = {{ws, IN_CREATE, "x"}, {ws, IN_CLOSE_WRITE, "x"}, {ws, IN_DELETE, "x"}, {ws, IN_DELETE_SELF, ""}, {ws, IN_IGNORED, ""}};
    check(in_order(e, n, sub, 5) && find(e, n, 0, wd, IN_DELETE | IN_ISDIR, "sub") >= 0, "a watched folder sees its own removal");
    put_file(in_w("o"), "o", 1);
    int wo = inotify_add_watch(fd, in_w("o"), IN_MODIFY | IN_ONESHOT);
    int o = open(in_w("o"), O_WRONLY);
    pwrite(o, "1", 1, 0);
    pwrite(o, "22", 2, 0);
    close(o);
    n = drain(fd, e, EVENTS);
    int first = find(e, n, 0, wo, IN_MODIFY, "");
    check(first >= 0 && find(e, n, first + 1, wo, IN_MODIFY, "") < 0 && find(e, n, first + 1, wo, IN_IGNORED, "") > first, "IN_ONESHOT reports once and then IN_IGNORED");
    int wm = inotify_add_watch(fd, in_w("o"), IN_MODIFY);
    check(inotify_add_watch(fd, in_w("o"), IN_ATTRIB | IN_MASK_ADD) == wm, "IN_MASK_ADD keeps the watch descriptor");
    chmod(in_w("o"), 0640);
    put_file(in_w("o"), "o", 1);
    n = drain(fd, e, EVENTS);
    check(find(e, n, 0, wm, IN_ATTRIB, "") >= 0 && find(e, n, 0, wm, IN_MODIFY, "") >= 0, "IN_MASK_ADD adds to the mask");
    inotify_add_watch(fd, in_w("o"), IN_ATTRIB);
    put_file(in_w("o"), "o", 1);
    n = drain(fd, e, EVENTS);
    check(find(e, n, 0, wm, IN_MODIFY, "") < 0, "a new mask replaces the old one");
    check(inotify_rm_watch(fd, wm) == 0, "inotify_rm_watch");
    put_file(in_w("o"), "o", 1);
    n = drain(fd, e, EVENTS);
    check(find(e, n, 0, wm, IN_IGNORED, "") >= 0 && find(e, n, 0, wm, IN_MODIFY, "") < 0, "a removed watch reports nothing more");
    if (strcmp(kind, "ram") == 0 || strcmp(kind, "bfs") == 0) {
        put_file(in_w("h1"), "h", 1);
        int linked = link(in_w("h1"), in_w("h2"));
        int wh = inotify_add_watch(fd, in_w("h2"), IN_ALL_EVENTS);
        drain(fd, e, EVENTS);
        unlink(in_w("h1"));
        put_file(in_w("h2"), "hh", 2);
        n = drain(fd, e, EVENTS);
        check(linked == 0 && wh > 0 && find(e, n, 0, wh, IN_ATTRIB, "") >= 0 && find(e, n, 0, wh, IN_DELETE_SELF, "") < 0 && find(e, n, 0, wh, IN_MODIFY, "") >= 0, "a hard-linked file keeps its watch when one name goes");
        unlink(in_w("h2"));
        n = drain(fd, e, EVENTS);
        check(find(e, n, 0, wh, IN_DELETE_SELF, "") >= 0, "removing the last name gives DELETE_SELF");
    }
    unlink(in_w("o"));
    close(fd);
}

static void inotify_blocking(void) {
    int fd = inotify_init1(0);
    int wd = inotify_add_watch(fd, watched, IN_CREATE);
    pthread_t th;
    struct timespec t0;
    clock_gettime(CLOCK_MONOTONIC, &t0);
    pthread_create(&th, NULL, late_create, (void *)in_w("late"));
    char buf[256] __attribute__((aligned(__alignof__(struct inotify_event))));
    ssize_t n = read(fd, buf, sizeof buf);
    long waited = ms_since(&t0);
    struct inotify_event *e = (struct inotify_event *)buf;
    check(n >= (ssize_t)sizeof *e && e->wd == wd && e->mask == IN_CREATE && strcmp(e->name, "late") == 0 && waited >= 150, "a blocking read waits for the next event");
    pthread_join(th, NULL);
    unlink(in_w("late"));
    close(fd);
}

static void inotify_overflow(void) {
    struct ev e[EVENTS];
    mkdir(in_w("ov"), 0755);
    int fd = inotify_init1(IN_NONBLOCK);
    int wd = inotify_add_watch(fd, in_w("ov"), IN_CREATE | IN_DELETE);
    for (int i = 0; i < 8300; i++) {
        int f = open(in_w("ov/x"), O_CREAT | O_WRONLY, 0644);
        close(f);
        unlink(in_w("ov/x"));
    }
    char *buf = malloc(1 << 20);
    long total = 0;
    struct inotify_event last = {0};
    for (;;) {
        ssize_t n = read(fd, buf, 1 << 20);
        if (n <= 0) break;
        for (char *p = buf; p < buf + n;) {
            struct inotify_event *x = (struct inotify_event *)p;
            last = *x;
            total++;
            p += sizeof *x + x->len;
        }
    }
    free(buf);
    printf("   %ld events read, the last one %#x on %d\n", total, last.mask, last.wd);
    check(wd > 0 && total == 16385 && last.mask == IN_Q_OVERFLOW && last.wd == -1, "a full queue ends with IN_Q_OVERFLOW");
    int f = open(in_w("ov/y"), O_CREAT | O_WRONLY, 0644);
    close(f);
    check(drain(fd, e, EVENTS) == 1, "events queue again once the reader catches up");
    unlink(in_w("ov/y"));
    rmdir(in_w("ov"));
    close(fd);
}

static void inotify_shell(void) {
    struct ev e[EVENTS];
    int fd = inotify_init1(IN_NONBLOCK);
    int wd = inotify_add_watch(fd, watched, IN_ALL_EVENTS & ~(IN_OPEN | IN_ACCESS | IN_CLOSE_NOWRITE));
    char line[1200];
    snprintf(line, sizeof line, "echo hi > %s; mv %s %s; touch %s; rm %s; mkdir %s; rmdir %s", in_w("s"), in_w("s"), in_w("t"), in_w("t"), in_w("t"), in_w("m"), in_w("m"));
    long status = shell(line);
    int n = drain(fd, e, EVENTS);
    struct want cmds[] = {{wd, IN_CREATE, "s"}, {wd, IN_CLOSE_WRITE, "s"}, {wd, IN_MOVED_FROM, "s"}, {wd, IN_MOVED_TO, "t"}, {wd, IN_ATTRIB, "t"}, {wd, IN_DELETE, "t"}, {wd, IN_CREATE | IN_ISDIR, "m"}, {wd, IN_DELETE | IN_ISDIR, "m"}};
    check(status == 0 && in_order(e, n, cmds, 8), "shell commands are seen: echo >, mv, touch, rm, mkdir, rmdir");
    snprintf(line, sizeof line, "mkdir -p %s; echo z > %s; echo y > %s", in_w("tree/k"), in_w("tree/k/z"), in_w("tree/top"));
    shell(line);
    int wk = inotify_add_watch(fd, in_w("tree/k"), IN_ALL_EVENTS);
    drain(fd, e, EVENTS);
    snprintf(line, sizeof line, "rm -r %s", in_w("tree"));
    status = shell(line);
    n = drain(fd, e, EVENTS);
    struct want tree[] = {{wk, IN_DELETE, "z"}, {wk, IN_DELETE_SELF, ""}, {wk, IN_IGNORED, ""}};
    check(status == 0 && in_order(e, n, tree, 3) && find(e, n, 0, wd, IN_DELETE | IN_ISDIR, "tree") >= 0, "rm -r reaches watches inside the tree");
    close(fd);
}

static void inotify_watcher(void) {
    char where[300];
    snprintf(where, sizeof where, "%s/w2", base);
    mkdir(where, 0755);
    int out[2];
    pipe(out);
    pid_t pid = fork();
    if (pid == 0) {
        dup2(out[1], 1);
        dup2(out[1], 2);
        close(out[0]);
        close(out[1]);
        execl("/Applications/fwatch.app", "fwatch", "-m", "-c", "6", "-t", "20", "-e", "create,modify,close_write,move,delete", where, (char *)NULL);
        _exit(127);
    }
    close(out[1]);
    char text[4096] = {0};
    size_t have = 0;
    while (!strstr(text, "Watches established.\n") && have < sizeof text - 1) {
        ssize_t r = read(out[0], text + have, sizeof text - 1 - have);
        if (r <= 0) break;
        have += r;
    }
    check(strstr(text, "Watches established.\n") != NULL, "fwatch says it is watching");
    char p[320], q[320];
    snprintf(p, sizeof p, "%s/p", where);
    snprintf(q, sizeof q, "%s/q", where);
    put_file(p, "pp", 2);
    rename(p, q);
    unlink(q);
    for (;;) {
        ssize_t r = read(out[0], text + have, sizeof text - 1 - have);
        if (r <= 0) break;
        have += r;
    }
    close(out[0]);
    int st = -1;
    waitpid(pid, &st, 0);
    char expect[2048];
    snprintf(expect, sizeof expect,
             "Watches established.\n%s CREATE p\n%s MODIFY p\n%s CLOSE_WRITE p\n%s MOVED_FROM p\n%s MOVED_TO q\n%s DELETE q\n",
             where, where, where, where, where, where);
    if (strcmp(text, expect) != 0) printf("   fwatch printed:\n%s", text);
    check(WIFEXITED(st) && WEXITSTATUS(st) == 0 && strcmp(text, expect) == 0, "fwatch reports a create, write, rename and delete");
    rmdir(where);
}

static void test_sendfile(int port) {
    fill(pattern, BIG, 5);
    check(put_file(at("src"), pattern, BIG) == 0, "write a 300 KiB source file");
    int src = open(at("src"), O_RDONLY);
    int dst = open(at("dst"), O_CREAT | O_RDWR | O_TRUNC, 0644);
    long total = 0;
    for (;;) {
        ssize_t n = sendfile(dst, src, NULL, BIG);
        if (n <= 0) break;
        total += n;
    }
    static unsigned char back[BIG];
    check(total == BIG && lseek(src, 0, SEEK_CUR) == BIG && get_file(at("dst"), back, BIG) == BIG && memcmp(back, pattern, BIG) == 0, "sendfile copies a file to a file and moves the offset");
    off_t off = 1000;
    lseek(src, 7, SEEK_SET);
    int d2 = open(at("dst2"), O_CREAT | O_RDWR | O_TRUNC, 0644);
    ssize_t n = sendfile(d2, src, &off, 5000);
    check(n == 5000 && off == 6000 && lseek(src, 0, SEEK_CUR) == 7 && pread(d2, back, 5000, 0) == 5000 && memcmp(back, pattern + 1000, 5000) == 0, "sendfile with an offset leaves the file offset alone");
    off = BIG + 10;
    check(sendfile(d2, src, &off, 100) == 0, "sendfile past the end gives 0");
    off = -1;
    check(errno_is(sendfile(d2, src, &off, 100), EINVAL), "sendfile with a negative offset says EINVAL");
    int pfd[2];
    pipe(pfd);
    off = 0;
    n = sendfile(pfd[1], src, &off, 100000);
    ssize_t r = read(pfd[0], back, sizeof back);
    check(n > 0 && n <= 65536 && r == n && memcmp(back, pattern, n) == 0, "sendfile fills a pipe");
    check(errno_is(sendfile(d2, pfd[0], NULL, 10), EINVAL), "sendfile from a pipe says EINVAL");
    check(errno_is(sendfile(d2, 99, NULL, 10), EBADF), "sendfile from a closed descriptor says EBADF");
    int app = open(at("dst2"), O_WRONLY | O_APPEND);
    off = 0;
    check(errno_is(sendfile(app, src, &off, 10), EINVAL), "sendfile to an O_APPEND file says EINVAL");
    close(app);
    int sv[2];
    socketpair(AF_UNIX, SOCK_STREAM, 0, sv);
    off = 4096;
    n = sendfile(sv[0], src, &off, 8192);
    r = read(sv[1], back, sizeof back);
    check(n == 8192 && r == 8192 && memcmp(back, pattern + 4096, 8192) == 0 && off == 4096 + 8192, "sendfile to a socket");
    int zero = open("/dev/zero", O_RDONLY);
    memset(back, 1, 100);
    n = sendfile(pfd[1], zero, NULL, 100);
    r = read(pfd[0], back, 100);
    check(n == 100 && r == 100 && back[0] == 0 && back[99] == 0, "sendfile from /dev/zero");
    close(zero);
    put_file(at("hello"), "sendfile to stdout works\n", 25);
    int h = open(at("hello"), O_RDONLY);
    fflush(stdout);
    check(sendfile(1, h, NULL, 100) == 25, "sendfile to the terminal");
    close(h);
    signal(SIGPIPE, SIG_IGN);
    close(pfd[0]);
    off = 0;
    check(errno_is(sendfile(pfd[1], src, &off, 10), EPIPE), "sendfile to a pipe nobody reads says EPIPE");
    close(pfd[1]);
    if (port > 0) {
        int s = socket(AF_INET, SOCK_STREAM, 0);
        struct sockaddr_in sa = {.sin_family = AF_INET, .sin_port = htons(port)};
        inet_pton(AF_INET, "10.0.2.2", &sa.sin_addr);
        long sent = 0;
        if (s >= 0 && connect(s, (struct sockaddr *)&sa, sizeof sa) == 0) {
            off = 0;
            while (sent < BIG) {
                n = sendfile(s, src, &off, BIG - sent);
                if (n <= 0) break;
                sent += n;
            }
            shutdown(s, SHUT_WR);
            char c;
            read(s, &c, 1);
        }
        close(s);
        printf("   tcp sent %ld bytes\n", sent);
        check(sent == BIG, "sendfile to a TCP connection");
    }
    close(sv[0]);
    close(sv[1]);
    close(d2);
    close(dst);
    close(src);
    unlink(at("dst"));
    unlink(at("dst2"));
    unlink(at("hello"));
}

static void test_splice(void) {
    static unsigned char back[BIG];
    int src = open(at("src"), O_RDONLY);
    int pfd[2], qfd[2];
    pipe(pfd);
    pipe(qfd);
    loff_t off = 100;
    ssize_t n = splice(src, &off, pfd[1], NULL, 5000, 0);
    check(n == 5000 && off == 5100 && lseek(src, 0, SEEK_CUR) == 0, "splice a file into a pipe at an offset");
    n = splice(pfd[0], NULL, qfd[1], NULL, 3000, 0);
    check(n == 3000, "splice from a pipe to a pipe");
    int out = open(at("spliced"), O_CREAT | O_RDWR | O_TRUNC, 0644);
    loff_t woff = 10;
    n = splice(qfd[0], NULL, out, &woff, 3000, 0);
    ssize_t m = splice(pfd[0], NULL, out, NULL, 2000, 0);
    check(n == 3000 && woff == 3010 && m == 2000 && lseek(out, 0, SEEK_CUR) == 2000, "splice from pipes into a file, with and without an offset");
    pread(out, back, 2000, 0);
    int ok = memcmp(back, pattern + 3100, 2000) == 0;
    pread(out, back, 3000, 10);
    check(ok && memcmp(back + 1990, pattern + 100 + 1990, 1010) == 0, "spliced data lands where it should");
    n = splice(src, NULL, pfd[1], NULL, 1000, 0);
    check(n == 1000 && lseek(src, 0, SEEK_CUR) == 1000, "splice without an offset moves the file offset");
    read(pfd[0], back, 1000);
    check(errno_is(splice(src, NULL, out, NULL, 10, 0), EINVAL), "splice between two files says EINVAL");
    check(errno_is(splice(pfd[0], &off, out, NULL, 10, 0), ESPIPE), "an offset for a pipe says ESPIPE");
    check(errno_is(splice(pfd[0], NULL, pfd[1], NULL, 10, 0), EINVAL), "splice from a pipe to itself says EINVAL");
    check(errno_is(splice(pfd[0], NULL, out, NULL, 10, 0x100), EINVAL), "splice with unknown flags says EINVAL");
    check(errno_is(splice(pfd[0], NULL, out, NULL, 10, SPLICE_F_NONBLOCK), EAGAIN), "SPLICE_F_NONBLOCK on an empty pipe says EAGAIN");
    int sv[2];
    socketpair(AF_UNIX, SOCK_STREAM, 0, sv);
    write(sv[1], "from a socket", 13);
    n = splice(sv[0], NULL, pfd[1], NULL, 100, 0);
    m = read(pfd[0], back, 100);
    check(n == 13 && m == 13 && memcmp(back, "from a socket", 13) == 0, "splice from a socket into a pipe");
    write(pfd[1], "to a socket", 11);
    n = splice(pfd[0], NULL, sv[0], NULL, 100, 0);
    m = read(sv[1], back, 100);
    check(n == 11 && m == 11 && memcmp(back, "to a socket", 11) == 0, "splice from a pipe into a socket");
    close(pfd[1]);
    check(splice(pfd[0], NULL, out, NULL, 10, 0) == 0, "splice from a drained pipe with no writer gives 0");
    signal(SIGPIPE, SIG_IGN);
    close(qfd[0]);
    check(errno_is(splice(src, NULL, qfd[1], NULL, 10, 0), EPIPE), "splice into a pipe nobody reads says EPIPE");
    close(qfd[1]);
    close(pfd[0]);
    close(sv[0]);
    close(sv[1]);
    close(out);
    close(src);
    unlink(at("spliced"));
}

static void test_tee_vmsplice(void) {
    int a[2], b[2];
    pipe(a);
    pipe(b);
    write(a[1], "copied twice", 12);
    char x[64] = {0}, y[64] = {0};
    ssize_t n = tee(a[0], b[1], 100, 0);
    ssize_t r1 = read(b[0], x, sizeof x), r2 = read(a[0], y, sizeof y);
    check(n == 12 && r1 == 12 && r2 == 12 && memcmp(x, "copied twice", 12) == 0 && memcmp(y, "copied twice", 12) == 0, "tee copies without consuming");
    check(errno_is(tee(a[0], a[1], 10, 0), EINVAL), "tee to the same pipe says EINVAL");
    int f = open(at("src"), O_RDONLY);
    check(errno_is(tee(f, b[1], 10, 0), EINVAL), "tee from a file says EINVAL");
    close(f);
    check(errno_is(tee(a[0], b[1], 10, SPLICE_F_NONBLOCK), EAGAIN), "tee from an empty pipe with SPLICE_F_NONBLOCK says EAGAIN");
    char p1[] = "vm", p2[] = "splice";
    struct iovec iov[2] = {{p1, 2}, {p2, 6}};
    n = vmsplice(a[1], iov, 2, 0);
    memset(x, 0, sizeof x);
    r1 = read(a[0], x, sizeof x);
    check(n == 8 && r1 == 8 && memcmp(x, "vmsplice", 8) == 0, "vmsplice gathers into a pipe");
    write(a[1], "scattered", 9);
    char s1[4] = {0}, s2[16] = {0};
    struct iovec out[2] = {{s1, 4}, {s2, 16}};
    n = vmsplice(a[0], out, 2, 0);
    check(n == 9 && memcmp(s1, "scat", 4) == 0 && memcmp(s2, "tered", 5) == 0, "vmsplice scatters out of a pipe");
    f = open(at("src"), O_RDONLY);
    check(errno_is(vmsplice(f, iov, 2, 0), EBADF), "vmsplice on a file says EBADF");
    close(f);
    close(a[0]);
    close(a[1]);
    close(b[0]);
    close(b[1]);
}

static void test_fallocate(void) {
    int f = open(at("alloc"), O_CREAT | O_RDWR | O_TRUNC, 0644);
    write(f, "abcdefgh", 8);
    check(fallocate(f, 0, 0, 65536) == 0 && size_of(at("alloc")) == 65536, "fallocate grows a file");
    unsigned char back[64];
    check(pread(f, back, 16, 8) == 16 && back[0] == 0 && back[15] == 0 && pread(f, back, 8, 0) == 8 && memcmp(back, "abcdefgh", 8) == 0, "the new space reads as zeros and the old data stays");
    check(fallocate(f, FALLOC_FL_KEEP_SIZE, 60000, 100000) == 0 && size_of(at("alloc")) == 65536, "FALLOC_FL_KEEP_SIZE keeps the size");
    check(fallocate(f, 0, 100, 200) == 0 && size_of(at("alloc")) == 65536, "fallocate inside the file changes nothing");
    int r = fallocate(f, FALLOC_FL_PUNCH_HOLE | FALLOC_FL_KEEP_SIZE, 2, 4);
    if (strcmp(kind, "ram") == 0) {
        check(r == 0 && pread(f, back, 8, 0) == 8 && memcmp(back, "ab\0\0\0\0gh", 8) == 0 && size_of(at("alloc")) == 65536, "FALLOC_FL_PUNCH_HOLE zeroes a range in memory");
        check(fallocate(f, FALLOC_FL_ZERO_RANGE, 65530, 10) == 0 && size_of(at("alloc")) == 65540, "FALLOC_FL_ZERO_RANGE in memory");
    } else {
        check(errno_is(r, EOPNOTSUPP), "FALLOC_FL_PUNCH_HOLE says EOPNOTSUPP here");
    }
    check(errno_is(fallocate(f, FALLOC_FL_PUNCH_HOLE, 0, 4), EOPNOTSUPP), "FALLOC_FL_PUNCH_HOLE without KEEP_SIZE says EOPNOTSUPP");
    check(errno_is(fallocate(f, FALLOC_FL_COLLAPSE_RANGE, 0, 4096), EOPNOTSUPP), "FALLOC_FL_COLLAPSE_RANGE says EOPNOTSUPP");
    check(errno_is(fallocate(f, 0, 0, 0), EINVAL), "fallocate of no bytes says EINVAL");
    check(errno_is(fallocate(f, 0, -1, 10), EINVAL), "fallocate at a negative offset says EINVAL");
    close(f);
    f = open(at("alloc"), O_RDONLY);
    check(errno_is(fallocate(f, 0, 0, 10), EBADF), "fallocate on a read-only descriptor says EBADF");
    close(f);
    int pfd[2];
    pipe(pfd);
    check(errno_is(fallocate(pfd[1], 0, 0, 10), ESPIPE), "fallocate on a pipe says ESPIPE");
    close(pfd[0]);
    close(pfd[1]);
    f = open(at("alloc"), O_RDWR);
    check(posix_fallocate(f, 0, 70000) == 0 && size_of(at("alloc")) == 70000, "posix_fallocate");
    close(f);
    unlink(at("alloc"));
}

static void test_truncate(void) {
    put_file(at("trunc"), "0123456789", 10);
    check(truncate(at("trunc"), 4) == 0 && size_of(at("trunc")) == 4, "truncate a path shorter");
    check(truncate(at("trunc"), 5000) == 0 && size_of(at("trunc")) == 5000, "truncate a path longer");
    check(errno_is(truncate(at("trunc"), -1), EINVAL), "truncate to a negative length says EINVAL");
    check(errno_is(truncate(at("missing"), 1), ENOENT), "truncate of a missing path says ENOENT");
    check(errno_is(truncate(base, 1), EISDIR), "truncate of a folder says EISDIR");
    int f = open(at("trunc"), O_RDWR);
    check(errno_is(ftruncate(f, -5), EINVAL), "ftruncate to a negative length says EINVAL");
    close(f);
    unlink(at("trunc"));
}

static void test_vectors(void) {
    int f = open(at("vec"), O_CREAT | O_RDWR | O_TRUNC, 0644);
    char a[] = "alpha-", b[] = "beta-", c[] = "gamma";
    struct iovec w[3] = {{a, 6}, {b, 5}, {c, 5}};
    check(pwritev(f, w, 3, 100) == 16 && lseek(f, 0, SEEK_CUR) == 0, "pwritev at an offset");
    char r1[8] = {0}, r2[16] = {0};
    struct iovec r[2] = {{r1, 6}, {r2, 10}};
    check(preadv(f, r, 2, 100) == 16 && memcmp(r1, "alpha-", 6) == 0 && memcmp(r2, "beta-gamma", 10) == 0, "preadv at an offset");
    struct iovec one[1] = {{a, 6}};
    check(syscall(SYS_pwritev2, f, one, 1, (long)-1, 0L, 0) == 6 && lseek(f, 0, SEEK_CUR) == 6, "pwritev2 at -1 writes at the file offset");
    lseek(f, 100, SEEK_SET);
    memset(r1, 0, sizeof r1);
    check(syscall(SYS_preadv2, f, r, 1, (long)-1, 0L, 0) == 6 && memcmp(r1, "alpha-", 6) == 0 && lseek(f, 0, SEEK_CUR) == 106, "preadv2 at -1 reads at the file offset");
    check(syscall(SYS_preadv2, f, r, 2, 100L, 0L, 0) == 16, "preadv2 at an offset");
    check(syscall(SYS_pwritev2, f, one, 1, 200L, 0L, RWF_DSYNC) == 6, "pwritev2 with RWF_DSYNC");
    check(errno_is(syscall(SYS_preadv2, f, r, 2, 100L, 0L, RWF_NOWAIT), EOPNOTSUPP), "preadv2 with RWF_NOWAIT says EOPNOTSUPP");
    check(errno_is(preadv(f, r, 2, -5), EINVAL), "preadv at a negative offset says EINVAL");
    int pfd[2];
    pipe(pfd);
    check(errno_is(preadv(pfd[0], r, 2, 0), ESPIPE), "preadv on a pipe says ESPIPE");
    close(pfd[0]);
    close(pfd[1]);
    close(f);
    unlink(at("vec"));
}

static void test_copy_range(void) {
    int src = open(at("src"), O_RDONLY);
    int dst = open(at("copy"), O_CREAT | O_RDWR | O_TRUNC, 0644);
    loff_t in = 10, out = 0;
    ssize_t n = copy_file_range(src, &in, dst, &out, 4000, 0);
    unsigned char back[4000];
    check(n == 4000 && in == 4010 && out == 4000 && pread(dst, back, 4000, 0) == 4000 && memcmp(back, pattern + 10, 4000) == 0, "copy_file_range");
    in = BIG;
    check(copy_file_range(src, &in, dst, NULL, 100, 0) == 0, "copy_file_range at the end of the file gives 0");
    in = 0;
    out = 100;
    check(errno_is(copy_file_range(dst, &in, dst, &out, 1000, 0), EINVAL), "copy_file_range over itself says EINVAL");
    in = 0;
    out = 2000;
    check(copy_file_range(dst, &in, dst, &out, 1000, 0) == 1000, "copy_file_range within one file without overlap");
    int pfd[2];
    pipe(pfd);
    check(errno_is(copy_file_range(src, NULL, pfd[1], NULL, 10, 0), EINVAL), "copy_file_range to a pipe says EINVAL");
    int dir = open(base, O_RDONLY | O_DIRECTORY);
    check(errno_is(copy_file_range(dir, NULL, dst, NULL, 10, 0), EISDIR), "copy_file_range from a folder says EISDIR");
    check(errno_is(copy_file_range(src, NULL, dst, NULL, 10, 1), EINVAL), "copy_file_range with flags says EINVAL");
    close(dir);
    close(pfd[0]);
    close(pfd[1]);
    close(src);
    close(dst);
    unlink(at("copy"));
}

int main(int argc, char **argv) {
    snprintf(base, sizeof base, "%s", argc > 1 ? argv[1] : "/tmp/fileio");
    if (argc > 2) kind = argv[2];
    int port = argc > 3 ? atoi(argv[3]) : 0;
    mkdir(base, 0755);
    snprintf(watched, sizeof watched, "%s/w", base);
    mkdir(watched, 0755);
    printf("fileio: %s (%s)\n", base, kind);
    inotify_errors();
    inotify_folder();
    inotify_self();
    inotify_blocking();
    if (strcmp(kind, "ram") == 0) inotify_overflow();
    inotify_shell();
    inotify_watcher();
    test_sendfile(port);
    test_splice();
    test_tee_vmsplice();
    test_fallocate();
    test_truncate();
    test_vectors();
    test_copy_range();
    unlink(at("src"));
    rmdir(watched);
    rmdir(base);
    printf("fileio %s: %s\n", kind, failures ? "FAILED" : "all ok");
    return failures != 0;
}
