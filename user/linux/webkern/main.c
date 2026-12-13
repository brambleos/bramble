#include "common.h"

#include <sys/sysinfo.h>

int failures;
const char *area = "webkern";
char self_path[PATH_MAX];

void report(int ok, int err, const char *fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    printf("%s %s: ", ok ? "ok" : "BAD", area);
    vprintf(fmt, ap);
    if (!ok && err) printf(" (errno %d %s)", err, strerror(err));
    printf("\n");
    va_end(ap);
    fflush(stdout);
    if (!ok) failures++;
}

void note(const char *fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    printf("note %s: ", area);
    vprintf(fmt, ap);
    printf("\n");
    va_end(ap);
    fflush(stdout);
}

long now_us(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec * 1000000L + t.tv_nsec / 1000;
}

long now_ms(void) {
    return now_us() / 1000;
}

void sleep_ms(long ms) {
    struct timespec t = { ms / 1000, (ms % 1000) * 1000000L };
    while (nanosleep(&t, &t) < 0 && errno == EINTR) {}
}

int cores(void) {
    cpu_set_t set;
    CPU_ZERO(&set);
    if (sched_getaffinity(0, sizeof set, &set) != 0) return 1;
    return CPU_COUNT(&set);
}

int pin(int core) {
    cpu_set_t set;
    CPU_ZERO(&set);
    CPU_SET(core, &set);
    return sched_setaffinity(0, sizeof set, &set);
}

pid_t tid(void) {
    return (pid_t)syscall(SYS_gettid);
}

int write_all(int fd, const void *data, size_t n) {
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

int read_all(int fd, void *data, size_t n) {
    char *p = data;
    while (n) {
        ssize_t k = read(fd, p, n);
        if (k < 0 && errno == EINTR) continue;
        if (k <= 0) return -1;
        p += k;
        n -= k;
    }
    return 0;
}

ssize_t send_fds(int sock, const int *fds, int n, const void *data, size_t len, int flags) {
    struct msghdr m = {0};
    struct iovec io = { (void *)data, len };
    m.msg_iov = &io;
    m.msg_iovlen = 1;
    char *buf = NULL;
    if (n) {
        size_t space = CMSG_SPACE(sizeof(int) * n);
        buf = calloc(1, space);
        m.msg_control = buf;
        m.msg_controllen = space;
        struct cmsghdr *c = CMSG_FIRSTHDR(&m);
        c->cmsg_level = SOL_SOCKET;
        c->cmsg_type = SCM_RIGHTS;
        c->cmsg_len = CMSG_LEN(sizeof(int) * n);
        memcpy(CMSG_DATA(c), fds, sizeof(int) * n);
    }
    ssize_t r = sendmsg(sock, &m, flags);
    int e = errno;
    free(buf);
    errno = e;
    return r;
}

ssize_t recv_fds(int sock, int *fds, int *n, int max, void *data, size_t len, int flags, int *mflags) {
    struct msghdr m = {0};
    struct iovec io = { data, len };
    size_t space = max ? CMSG_SPACE(sizeof(int) * max) : 0;
    char *buf = space ? calloc(1, space) : NULL;
    m.msg_iov = &io;
    m.msg_iovlen = 1;
    m.msg_control = buf;
    m.msg_controllen = space;
    ssize_t r = recvmsg(sock, &m, flags);
    int e = errno;
    *n = 0;
    if (r >= 0 && space)
        for (struct cmsghdr *c = CMSG_FIRSTHDR(&m); c; c = CMSG_NXTHDR(&m, c))
            if (c->cmsg_level == SOL_SOCKET && c->cmsg_type == SCM_RIGHTS) {
                int k = (int)((c->cmsg_len - CMSG_LEN(0)) / sizeof(int));
                memcpy(fds + *n, CMSG_DATA(c), k * sizeof(int));
                *n += k;
            }
    if (mflags) *mflags = m.msg_flags;
    free(buf);
    errno = e;
    return r;
}

int cloexec(int fd) {
    int f = fcntl(fd, F_GETFD);
    return f >= 0 && (f & FD_CLOEXEC);
}

int valid_fd(int fd) {
    return fcntl(fd, F_GETFD) >= 0;
}

uint64_t fnv(const void *data, size_t n, uint64_t h) {
    const unsigned char *p = data;
    for (size_t i = 0; i < n; i++) h = (h ^ p[i]) * 0x100000001b3ull;
    return h;
}

long free_kib(void) {
    struct sysinfo si;
    if (sysinfo(&si) != 0) return -1;
    return (long)(si.freeram * si.mem_unit / 1024);
}

long rss_kib(void) {
    char buf[256];
    if (read_file("/proc/self/statm", buf, sizeof buf) <= 0) return -1;
    long size, rss;
    if (sscanf(buf, "%ld %ld", &size, &rss) != 2) return -1;
    return rss * (sysconf(_SC_PAGESIZE) / 1024);
}

int read_file(const char *path, char *buf, size_t size) {
    int fd = open(path, O_RDONLY | O_CLOEXEC);
    if (fd < 0) return -1;
    size_t got = 0;
    ssize_t n;
    while (got + 1 < size && (n = read(fd, buf + got, size - 1 - got)) > 0) got += n;
    int e = errno;
    close(fd);
    buf[got] = 0;
    errno = e;
    return n < 0 ? -1 : (int)got;
}

struct area_entry {
    const char *name;
    void (*run)(void);
    int seconds;
};

static const struct area_entry AREAS[] = {
    { "unix", test_unix, 120 },
    { "shm", test_shm, 120 },
    { "events", test_events, 120 },
    { "jit", test_jit, 120 },
    { "vm", test_vm, 240 },
    { "suspend", test_suspend, 180 },
    { "spawn", test_spawn, 120 },
    { "misc", test_misc, 240 },
};

static int run_area(const struct area_entry *a) {
    fflush(stdout);
    pid_t pid = fork();
    if (pid == 0) {
        area = a->name;
        alarm(a->seconds);
        a->run();
        fflush(stdout);
        _exit(failures > 100 ? 100 : failures);
    }
    if (pid < 0) {
        printf("BAD %s: fork failed (errno %d %s)\n", a->name, errno, strerror(errno));
        return 1;
    }
    int status;
    while (waitpid(pid, &status, 0) < 0 && errno == EINTR) {}
    int n = 0;
    if (WIFSIGNALED(status)) {
        int sig = WTERMSIG(status);
        printf("BAD %s: the test process %s (signal %d %s)\n", a->name, sig == SIGALRM ? "hung and was stopped" : "died", sig, strsignal(sig));
        n = 1;
    } else if (WIFEXITED(status)) {
        n = WEXITSTATUS(status);
    }
    if (n) printf("webkern %s: %d failed\n", a->name, n);
    else printf("webkern %s: all ok\n", a->name);
    fflush(stdout);
    return n;
}

int main(int argc, char **argv) {
    setvbuf(stdout, NULL, _IOLBF, 0);
    ssize_t k = readlink("/proc/self/exe", self_path, sizeof self_path - 1);
    if (k > 0) self_path[k] = 0;
    else snprintf(self_path, sizeof self_path, "%s", argv[0]);
    if (argc > 1 && strcmp(argv[1], "child") == 0) return child_main(argc - 1, argv + 1);
    int every = argc < 2 || strcmp(argv[1], "all") == 0;
    int total = 0, ran = 0;
    for (size_t i = 0; i < sizeof AREAS / sizeof AREAS[0]; i++) {
        int picked = every;
        for (int k = 1; k < argc && !picked; k++) picked = strcmp(argv[k], AREAS[i].name) == 0;
        if (!picked) continue;
        total += run_area(&AREAS[i]);
        ran++;
    }
    if (!ran) {
        printf("usage: webkern [all|unix|shm|events|jit|vm|suspend|spawn|misc ...]\n");
        return 2;
    }
    if (total) printf("webkern: %d failed\n", total);
    else printf("webkern: all ok\n");
    return total ? 1 : 0;
}

int child_main(int argc, char **argv) {
    area = "child";
    if (argc > 1 && strcmp(argv[1], "unix") == 0) return child_unix(argc - 1, argv + 1);
    if (argc > 1 && strcmp(argv[1], "shm") == 0) return child_shm(argc - 1, argv + 1);
    if (argc > 1 && strcmp(argv[1], "spawn") == 0) return child_spawn(argc - 1, argv + 1);
    if (argc > 1 && strcmp(argv[1], "wx") == 0) return child_wx();
    return 99;
}
