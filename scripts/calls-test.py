#!/usr/bin/env python3
import importlib.util
import os
import re
import subprocess
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("nettest", os.path.join(HERE, "net-test.py"))
net = importlib.util.module_from_spec(spec)
spec.loader.exec_module(net)

PROGRAM = r'''#define _GNU_SOURCE
#include <errno.h>
#include <pthread.h>
#include <stdio.h>
#include <string.h>
#include <fcntl.h>
#include <sys/epoll.h>
#include <sys/eventfd.h>
#include <sys/mman.h>
#include <sys/resource.h>
#include <time.h>
#include <unistd.h>

static int bad;
static int late_fd;

static void *late(void *arg)
{
    (void)arg;
    struct timespec pause = {0, 200000000};
    nanosleep(&pause, NULL);
    eventfd_write(late_fd, 9);
    return NULL;
}

static long ms_since(const struct timespec *a)
{
    struct timespec b;
    clock_gettime(CLOCK_MONOTONIC, &b);
    return (b.tv_sec - a->tv_sec) * 1000 + (b.tv_nsec - a->tv_nsec) / 1000000;
}

static void check(int ok, const char *what)
{
    printf("%s %s\n", ok ? "ok" : "BAD", what);
    bad += !ok;
}

int main(void)
{
    struct timespec res, t, a, b;
    check(clock_getres(CLOCK_MONOTONIC, &res) == 0 && res.tv_sec == 0 && res.tv_nsec > 0, "clock_getres monotonic");
    check(clock_getres(CLOCK_REALTIME, NULL) == 0, "clock_getres with no result");
    static const int ids[] = {CLOCK_REALTIME, CLOCK_MONOTONIC, CLOCK_PROCESS_CPUTIME_ID, CLOCK_THREAD_CPUTIME_ID,
                              CLOCK_MONOTONIC_RAW, CLOCK_REALTIME_COARSE, CLOCK_MONOTONIC_COARSE, CLOCK_BOOTTIME};
    for (unsigned i = 0; i < sizeof ids / sizeof *ids; i++) {
        char name[40];
        snprintf(name, sizeof name, "clock_gettime clock %d", ids[i]);
        check(clock_gettime(ids[i], &t) == 0, name);
    }
    check(clock_gettime(99, &t) == -1 && errno == EINVAL, "clock_gettime refuses an unknown clock");
    volatile unsigned long spin = 0;
    clock_gettime(CLOCK_MONOTONIC, &a);
    do {
        for (int i = 0; i < 1000000; i++)
            spin++;
        clock_gettime(CLOCK_MONOTONIC, &b);
    } while (b.tv_sec - a.tv_sec < 3);
    clock_gettime(CLOCK_PROCESS_CPUTIME_ID, &t);
    printf("cpu time after 3 s of spinning: %ld.%03ld s\n", (long)t.tv_sec, t.tv_nsec / 1000000);
    check(t.tv_sec > 0 || t.tv_nsec > 0, "process CPU time grows");
    pthread_attr_t attr;
    void *stack = NULL;
    size_t size = 0;
    check(pthread_getattr_np(pthread_self(), &attr) == 0 && pthread_attr_getstack(&attr, &stack, &size) == 0 && size >= 65536,
          "pthread_getattr_np on the main thread");
    printf("main thread stack %zu KiB\n", size >> 10);
    struct rlimit rl;
    check(getrlimit(RLIMIT_NOFILE, &rl) == 0 && rl.rlim_cur == 64 && sysconf(_SC_OPEN_MAX) == 64, "open file limit is 64");
    long page = sysconf(_SC_PAGESIZE);
    unsigned char *p = mmap(NULL, 3 * page, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    check(p != MAP_FAILED, "mmap three pages");
    memset(p, 0xab, 3 * page);
    check(madvise(p, page, MADV_DONTNEED) == 0 && p[0] == 0 && p[page - 1] == 0 && p[page] == 0xab, "MADV_DONTNEED hands back zeroed pages");
    check(madvise(p + page, page, MADV_FREE) == 0 && p[2 * page] == 0xab, "MADV_FREE");
    check(madvise(p, page, MADV_WILLNEED) == 0, "MADV_WILLNEED");
    check(mremap(p, 3 * page, page, 0) == p && p[0] == 0, "mremap shrinks in place");
    errno = 0;
    check(mremap(p + page, page, 2 * page, 0) == MAP_FAILED && errno == EFAULT, "mremap of unmapped memory says EFAULT");
    errno = 0;
    check(madvise(p + page, page, MADV_DONTNEED) == -1 && errno == ENOMEM, "madvise of unmapped memory says ENOMEM");
    eventfd_t v = 0;
    int efd = eventfd(3, EFD_NONBLOCK | EFD_CLOEXEC);
    check(efd >= 0 && eventfd_read(efd, &v) == 0 && v == 3, "eventfd starts at its initial value");
    errno = 0;
    check(eventfd_read(efd, &v) == -1 && errno == EAGAIN, "an empty eventfd says EAGAIN");
    check(eventfd_write(efd, 5) == 0 && eventfd_write(efd, 2) == 0 && eventfd_read(efd, &v) == 0 && v == 7, "eventfd adds up writes");
    int sem = eventfd(2, EFD_SEMAPHORE | EFD_NONBLOCK);
    check(eventfd_read(sem, &v) == 0 && v == 1 && eventfd_read(sem, &v) == 0 && v == 1 && eventfd_read(sem, &v) == -1, "eventfd semaphore mode");
    int ep = epoll_create1(EPOLL_CLOEXEC);
    int pfd[2];
    check(ep >= 0 && pipe2(pfd, O_NONBLOCK) == 0, "epoll_create1 and a pipe");
    struct epoll_event ev = {.events = EPOLLIN, .data.u64 = 42}, got[8];
    check(epoll_ctl(ep, EPOLL_CTL_ADD, pfd[0], &ev) == 0, "epoll_ctl add a pipe");
    ev.data.u64 = 7;
    check(epoll_ctl(ep, EPOLL_CTL_ADD, efd, &ev) == 0, "epoll_ctl add an eventfd");
    errno = 0;
    check(epoll_ctl(ep, EPOLL_CTL_ADD, efd, &ev) == -1 && errno == EEXIST, "epoll_ctl add twice says EEXIST");
    errno = 0;
    check(epoll_ctl(ep, EPOLL_CTL_DEL, sem, NULL) == -1 && errno == ENOENT, "epoll_ctl del of a stranger says ENOENT");
    check(epoll_wait(ep, got, 8, 0) == 0, "epoll_wait with nothing ready");
    check(write(pfd[1], "x", 1) == 1 && epoll_wait(ep, got, 8, 0) == 1 && got[0].data.u64 == 42 && (got[0].events & EPOLLIN), "epoll_wait sees the pipe");
    eventfd_write(efd, 1);
    check(epoll_wait(ep, got, 8, 0) == 2, "epoll_wait sees the pipe and the eventfd");
    check(epoll_wait(ep, got, 1, 0) == 1, "epoll_wait keeps to maxevents");
    char c;
    read(pfd[0], &c, 1);
    eventfd_read(efd, &v);
    struct timespec t0;
    clock_gettime(CLOCK_MONOTONIC, &t0);
    long waited;
    check(epoll_wait(ep, got, 8, 300) == 0 && (waited = ms_since(&t0)) >= 250, "epoll_wait times out");
    late_fd = efd;
    pthread_t th;
    clock_gettime(CLOCK_MONOTONIC, &t0);
    check(pthread_create(&th, NULL, late, NULL) == 0, "start a thread");
    int n = epoll_wait(ep, got, 8, -1);
    waited = ms_since(&t0);
    printf("epoll_wait woke after %ld ms\n", waited);
    check(n == 1 && got[0].data.u64 == 7 && waited >= 150, "epoll_wait sleeps until another thread writes the eventfd");
    pthread_join(th, NULL);
    eventfd_read(efd, &v);
    check(v == 9, "the thread's value arrives");
    ev.events = EPOLLIN | EPOLLET;
    ev.data.u64 = 42;
    check(epoll_ctl(ep, EPOLL_CTL_MOD, pfd[0], &ev) == 0, "epoll_ctl mod to edge-triggered");
    write(pfd[1], "yz", 2);
    check(epoll_wait(ep, got, 8, 0) == 1 && epoll_wait(ep, got, 8, 0) == 0, "edge-triggered reports a new edge once");
    read(pfd[0], &c, 1);
    read(pfd[0], &c, 1);
    ev.events = EPOLLIN | EPOLLONESHOT;
    check(epoll_ctl(ep, EPOLL_CTL_MOD, pfd[0], &ev) == 0, "epoll_ctl mod to one-shot");
    write(pfd[1], "a", 1);
    check(epoll_wait(ep, got, 8, 0) == 1 && epoll_wait(ep, got, 8, 0) == 0, "one-shot reports once until rearmed");
    check(epoll_ctl(ep, EPOLL_CTL_MOD, pfd[0], &ev) == 0 && epoll_wait(ep, got, 8, 0) == 1, "rearmed one-shot reports again");
    close(pfd[1]);
    ev.events = EPOLLIN;
    epoll_ctl(ep, EPOLL_CTL_MOD, pfd[0], &ev);
    read(pfd[0], &c, 1);
    check(epoll_wait(ep, got, 8, 0) == 1 && (got[0].events & EPOLLHUP), "a closed writer shows as EPOLLHUP");
    int file = open("/root/calls-file", O_CREAT | O_RDWR, 0600);
    errno = 0;
    check(file >= 0 && epoll_ctl(ep, EPOLL_CTL_ADD, file, &ev) == -1 && errno == EPERM, "epoll refuses a regular file");
    close(pfd[0]);
    check(epoll_wait(ep, got, 8, 0) == 0, "a closed descriptor drops out of the set");
    check(posix_fadvise(file, 0, 0, POSIX_FADV_SEQUENTIAL) == 0, "posix_fadvise");
    puts(bad ? "calls test: FAILED" : "calls test: all ok");
    return bad != 0;
}
'''


def main():
    tool, cpio, qemu = os.path.abspath(sys.argv[1]), sys.argv[2], sys.argv[3:]
    work = tempfile.mkdtemp(prefix="bramble-calls-")
    env = dict(os.environ)
    for line in subprocess.run([tool, "env"], capture_output=True, text=True, check=True).stdout.splitlines():
        m = re.match(r"export (\w+)='(.*)'$", line)
        if m:
            env[m.group(1)] = m.group(2)
    os.makedirs(os.path.join(work, "usr", "bin"))
    with open(os.path.join(work, "calls.c"), "w") as f:
        f.write(PROGRAM)
    subprocess.run([env["CC"], "-O2", "-Wall", "-o", os.path.join(work, "usr", "bin", "calls-test"), os.path.join(work, "calls.c")], env=env, check=True)
    subprocess.run([sys.executable, "-I", os.path.join(HERE, "mkcpio.py"), cpio, f"usr=@{os.path.join(work, 'usr')}"], check=True)
    g = net.Guest(qemu)
    g.deadline = time.time() + 600
    try:
        g.login()
        text = g.run("calls-test; echo calls-done-$?", "calls-done-", "calls-test did not finish", 120)
        g.finish()
    finally:
        g.close()
    if "calls test: all ok" not in text or "calls-done-0" not in text:
        print("\nFAIL:\n" + "\n".join(l for l in text.splitlines() if l.startswith("BAD")))
        return 1
    unknown = sorted(set(re.findall(r"unknown system call \d+", text)))
    print("\nPASS: clock_getres and the extra clocks, CPU-time clocks, pthread_getattr_np on the main thread, the open file limit, MADV_DONTNEED, mremap, eventfd, epoll and fadvise")
    if unknown:
        print("kernel said: " + ", ".join(unknown))
    return 0


if __name__ == "__main__":
    sys.exit(main())
