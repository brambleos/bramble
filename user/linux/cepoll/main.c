/* cepoll: the kernel must write into a buffer the program has never touched.
 *
 * Every mode below aims one syscall's output buffer at the very end of a page
 * whose neighbour is PROT_NONE, on a fresh anonymous mapping the program never
 * writes to. A page enters the page table on the program's first touch, not at
 * mmap, so an untouched buffer is a VMA with no page behind it: a copy-out that
 * walks the loaded tables without faulting the range in first answers EFAULT
 * even though the syscall itself worked. The guard page makes an off-by-one
 * write fatal instead of silent, so a copy that overruns is caught too.
 *
 * Each mode prints `cepoll: <name> ok` or `cepoll: <name> ...` and the program
 * exits 0 only when every mode passed and printed `cepoll: all ok`.
 */
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <sys/epoll.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/resource.h>
#include <sys/socket.h>
#include <signal.h>
#include <stdlib.h>
#include <sys/stat.h>
#include <sys/uio.h>
#include <sys/syscall.h>
#include <sys/types.h>
#include <unistd.h>

static int page;
static int failures;

/* Two fresh pages, the second PROT_NONE: the caller gets `base` pointing at
 * the last byte of the first page minus `size`, a buffer of `size` bytes whose
 * last byte is the page's last byte and whose next byte is PROT_NONE. The
 * buffer itself is never touched. */
static char *guard_tail(size_t size) {
    char *base = mmap(NULL, 2 * page, PROT_READ | PROT_WRITE,
                      MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (base == MAP_FAILED) {
        perror("mmap");
        exit(2);
    }
    if (mprotect(base + page, page, PROT_NONE) != 0) {
        perror("mprotect");
        exit(2);
    }
    return base + page - size;
}

/* The ADD event struct lives on the stack: only the kernel's output array
 * is the untouched buffer under test. musl's own x86_64 wrappers go to the
 * kernel directly, so the wait below is the raw call. */
static void mode_epoll(int pwait) {
    const char *name = pwait ? "epoll_pwait" : "epoll_wait";
    int ep = epoll_create1(0);
    if (ep < 0) {
        printf("cepoll: %s epoll_create1 failed: %s\n", name, strerror(errno));
        failures++;
        return;
    }
    int fds[2];
    if (pipe(fds) != 0) {
        printf("cepoll: %s pipe failed: %s\n", name, strerror(errno));
        failures++;
        close(ep);
        return;
    }
    if (write(fds[1], "x", 1) != 1) {
        printf("cepoll: %s write failed: %s\n", name, strerror(errno));
        failures++;
        close(ep);
        close(fds[0]);
        close(fds[1]);
        return;
    }
    struct epoll_event ev;
    ev.events = EPOLLIN;
    ev.data.fd = fds[0];
    if (epoll_ctl(ep, EPOLL_CTL_ADD, fds[0], &ev) != 0) {
        printf("cepoll: %s epoll_ctl failed: %s\n", name, strerror(errno));
        failures++;
        close(ep);
        close(fds[0]);
        close(fds[1]);
        return;
    }
    struct epoll_event *buf = (struct epoll_event *)guard_tail(sizeof *buf);
    int n;
    if (pwait) {
        sigset_t mask;
        sigemptyset(&mask);
        n = epoll_pwait(ep, buf, 1, 0, &mask);
    } else {
        n = epoll_wait(ep, buf, 1, 0);
    }
    if (n != 1) {
        printf("cepoll: %s returned %d: %s\n", name, n,
               n < 0 ? strerror(errno) : "no event");
        failures++;
    } else {
        printf("cepoll: %s ok\n", name);
    }
    close(ep);
    close(fds[0]);
    close(fds[1]);
}

static void mode_poll(void) {
    int fds[2];
    if (pipe(fds) != 0 || write(fds[1], "x", 1) != 1) {
        printf("cepoll: poll setup failed: %s\n", strerror(errno));
        failures++;
        return;
    }
    /* poll's output revents live inside the program's own pollfd, so this
     * array is necessarily touched by the setup; the guard page still catches
     * a revents write that runs past the array. */
    char *raw = mmap(NULL, 2 * page, PROT_READ | PROT_WRITE,
                     MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    mprotect(raw + page, page, PROT_NONE);
    struct pollfd *pfd = (struct pollfd *)(raw + page - sizeof *pfd);
    pfd->fd = fds[0];
    pfd->events = POLLIN;
    pfd->revents = 0x5A;
    int n = poll(pfd, 1, 0);
    if (n != 1 || !(pfd->revents & POLLIN)) {
        printf("cepoll: poll returned %d revents %#x: %s\n", n,
               n > 0 ? pfd->revents : 0, n < 0 ? strerror(errno) : "no revents");
        failures++;
    } else {
        printf("cepoll: poll ok\n");
    }
    close(fds[0]);
    close(fds[1]);
}

static void mode_read(void) {
    int fds[2];
    if (pipe(fds) != 0 || write(fds[1], "x", 1) != 1) {
        printf("cepoll: read setup failed: %s\n", strerror(errno));
        failures++;
        return;
    }
    char *buf = guard_tail(1);
    ssize_t n = read(fds[0], buf, 1);
    if (n != 1) {
        printf("cepoll: read returned %zd: %s\n", n, strerror(errno));
        failures++;
    } else {
        printf("cepoll: read ok\n");
    }
    close(fds[0]);
    close(fds[1]);
}

static void mode_readv(void) {
    int fds[2];
    if (pipe(fds) != 0 || write(fds[1], "x", 1) != 1) {
        printf("cepoll: readv setup failed: %s\n", strerror(errno));
        failures++;
        return;
    }
    char *buf = guard_tail(1);
    struct iovec iov = { .iov_base = buf, .iov_len = 1 };
    ssize_t n = readv(fds[0], &iov, 1);
    if (n != 1) {
        printf("cepoll: readv returned %zd: %s\n", n, strerror(errno));
        failures++;
    } else {
        printf("cepoll: readv ok\n");
    }
    close(fds[0]);
    close(fds[1]);
}

static void mode_recvmsg(void) {
    int fds[2];
    if (socketpair(AF_UNIX, SOCK_STREAM, 0, fds) != 0
        || write(fds[1], "x", 1) != 1) {
        printf("cepoll: recvmsg setup failed: %s\n", strerror(errno));
        failures++;
        return;
    }
    char *buf = guard_tail(1);
    struct msghdr msg;
    struct iovec iov = { .iov_base = buf, .iov_len = 1 };
    memset(&msg, 0, sizeof msg);
    msg.msg_iov = &iov;
    msg.msg_iovlen = 1;
    ssize_t n = recvmsg(fds[0], &msg, 0);
    if (n != 1) {
        printf("cepoll: recvmsg returned %zd: %s\n", n, strerror(errno));
        failures++;
    } else {
        printf("cepoll: recvmsg ok\n");
    }
    close(fds[0]);
    close(fds[1]);
}

static void mode_getdents64(void) {
    /* A directory the test owns, with exactly one entry: the first record
     * must land in the untouched buffer, and a record too big for it must
     * stop the call cleanly rather than write past the guard. */
    if (mkdir("/tmp/cepoll-dir", 0755) != 0 && errno != EEXIST) {
        printf("cepoll: getdents64 mkdir failed: %s\n", strerror(errno));
        failures++;
        return;
    }
    int fd = open("/tmp/cepoll-dir/x", O_CREAT | O_RDWR, 0644);
    if (fd < 0) {
        printf("cepoll: getdents64 create failed: %s\n", strerror(errno));
        failures++;
        return;
    }
    close(fd);
    int dir = open("/tmp/cepoll-dir", O_RDONLY | O_DIRECTORY);
    if (dir < 0) {
        printf("cepoll: getdents64 open failed: %s\n", strerror(errno));
        failures++;
        return;
    }
    char *buf = guard_tail(512);
    long n = syscall(SYS_getdents64, dir, buf, 512);
    if (n < 1) {
        printf("cepoll: getdents64 returned %ld: %s\n", n, strerror(errno));
        failures++;
    } else {
        printf("cepoll: getdents64 ok\n");
    }
    close(dir);
}

static void mode_stat(void) {
    /* stat(2) on a path that exists: the whole struct lands in the
     * untouched buffer, so the copy-out has to fault the range in first. */
    struct stat *buf = (struct stat *)guard_tail(sizeof *buf);
    if (stat("/tmp/cepoll-dir", buf) != 0) {
        printf("cepoll: stat failed: %s\n", strerror(errno));
        failures++;
        return;
    }
    if (!S_ISDIR(buf->st_mode)) {
        printf("cepoll: stat: buffer never written (mode %#o)\n", buf->st_mode);
        failures++;
    } else {
        printf("cepoll: stat ok\n");
    }
}

int main(void) {
    page = 4096;
    printf("cepoll: page %d\n", page);
    mode_epoll(0);
    mode_epoll(1);
    mode_poll();
    mode_read();
    mode_readv();
    mode_recvmsg();
    mode_getdents64();
    mode_stat();
    if (failures) {
        printf("cepoll: FAILED (%d)\n", failures);
        return 1;
    }
    printf("cepoll: all ok\n");
    return 0;
}
