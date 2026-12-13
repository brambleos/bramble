#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <pthread.h>
#include <signal.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/time.h>
#include <sys/uio.h>
#include <time.h>
#include <unistd.h>

#define PAGE 4096UL
#define SPAN (6 * PAGE)
#define CHUNK 3001

static int bad;

static uint8_t pat(unsigned seed, uint64_t i) {
    return (uint8_t)(i * 131u + seed * 29u + (i >> 12) * 7u);
}

static uint64_t fnv(uint64_t h, const uint8_t *p, size_t n) {
    for (size_t i = 0; i < n; i++) {
        h = (h ^ p[i]) * 0x100000001b3ULL;
    }
    return h;
}

static void die(const char *what) {
    printf("BAD %s (errno %d)\n", what, errno);
    exit(1);
}

static int open_or_die(const char *path, int flags) {
    int fd = open(path, flags, 0644);
    if (fd < 0) {
        die(path);
    }
    return fd;
}

static void put_all(int fd, const uint8_t *p, size_t n, off_t at) {
    while (n > 0) {
        ssize_t w = pwrite(fd, p, n, at);
        if (w <= 0) {
            die("pwrite");
        }
        p += w;
        n -= (size_t)w;
        at += w;
    }
}

static size_t get_all(int fd, uint8_t *p, size_t n, off_t at) {
    size_t got = 0;
    while (got < n) {
        ssize_t r = pread(fd, p + got, n - got, at + (off_t)got);
        if (r < 0) {
            die("pread");
        }
        if (r == 0) {
            break;
        }
        got += (size_t)r;
    }
    return got;
}

static uint8_t *pattern(unsigned seed, uint64_t off, uint64_t n) {
    uint8_t *p = malloc(n ? n : 1);
    if (!p) {
        die("malloc");
    }
    for (uint64_t i = 0; i < n; i++) {
        p[i] = pat(seed, off + i);
    }
    return p;
}

static void expect(const char *step, const char *how, const uint8_t *got, const uint8_t *want, size_t n) {
    for (size_t i = 0; i < n; i++) {
        if (got[i] != want[i]) {
            printf("BAD %s: %s byte %zu is %u, not %u\n", step, how, i, got[i], want[i]);
            bad++;
            return;
        }
    }
}

struct live {
    const char *path;
    int fd;
    uint8_t *shared;
    uint8_t *writable;
    uint8_t model[SPAN];
    size_t size;
};

static void check(struct live *l, const char *step) {
    struct stat st;
    if (fstat(l->fd, &st) != 0) {
        die("fstat");
    }
    if ((size_t)st.st_size != l->size) {
        printf("BAD %s: the size is %lld, not %zu\n", step, (long long)st.st_size, l->size);
        bad++;
    }
    uint8_t buf[SPAN];
    size_t got = get_all(l->fd, buf, SPAN, 0);
    if (got != l->size) {
        printf("BAD %s: pread gave %zu bytes, not %zu\n", step, got, l->size);
        bad++;
    }
    expect(step, "pread", buf, l->model, got < l->size ? got : l->size);
    expect(step, "the shared mapping", l->shared, l->model, l->size);
    expect(step, "the writable mapping", l->writable, l->model, l->size);
    size_t end = (l->size + PAGE - 1) & ~(PAGE - 1);
    for (size_t i = l->size; i < end; i++) {
        if (l->shared[i] != 0) {
            printf("BAD %s: byte %zu past the end of the file is %u in the mapping\n", step, i, l->shared[i]);
            bad++;
            break;
        }
    }
    printf("ok %s\n", step);
}

static void model_put(struct live *l, unsigned seed, size_t off, size_t n) {
    for (size_t i = 0; i < n; i++) {
        l->model[off + i] = pat(seed, off + i);
    }
    if (off + n > l->size) {
        l->size = off + n;
    }
}

static void model_size(struct live *l, size_t n) {
    if (n < l->size) {
        memset(l->model + n, 0, SPAN - n);
    }
    l->size = n;
}

static void map_live(struct live *l) {
    l->shared = mmap(0, SPAN, PROT_READ, MAP_SHARED, l->fd, 0);
    l->writable = mmap(0, SPAN, PROT_READ | PROT_WRITE, MAP_SHARED, l->fd, 0);
    if (l->shared == MAP_FAILED || l->writable == MAP_FAILED) {
        die("mmap");
    }
}

static void unmap_live(struct live *l) {
    munmap(l->shared, SPAN);
    munmap(l->writable, SPAN);
}

static int live(const char *path) {
    struct live l = {.path = path};
    l.fd = open_or_die(path, O_RDWR | O_CREAT | O_TRUNC);
    model_put(&l, 1, 0, 3 * PAGE + 100);
    put_all(l.fd, l.model, l.size, 0);
    map_live(&l);
    uint8_t *priv = mmap(0, SPAN, PROT_READ, MAP_PRIVATE, l.fd, 0);
    if (priv == MAP_FAILED) {
        die("mmap private");
    }
    check(&l, "written then mapped");
    expect("written then mapped", "the private mapping", priv, l.model, l.size);

    uint8_t *p = pattern(2, PAGE - 50, 200);
    put_all(l.fd, p, 200, PAGE - 50);
    free(p);
    model_put(&l, 2, PAGE - 50, 200);
    check(&l, "pwrite across a page boundary");
    expect("pwrite across a page boundary", "the private mapping", priv, l.model, l.size);
    munmap(priv, SPAN);

    for (size_t i = 0; i < 300; i++) {
        l.writable[2 * PAGE + 10 + i] = pat(3, 2 * PAGE + 10 + i);
    }
    model_put(&l, 3, 2 * PAGE + 10, 300);
    check(&l, "store through a shared mapping");

    if (ftruncate(l.fd, PAGE + 123) != 0) {
        die("ftruncate down");
    }
    model_size(&l, PAGE + 123);
    check(&l, "truncated into the second page");

    if (ftruncate(l.fd, 4 * PAGE) != 0) {
        die("ftruncate up");
    }
    model_size(&l, 4 * PAGE);
    check(&l, "grown with zeros");

    int again = open_or_die(path, O_RDWR | O_TRUNC);
    memset(l.model, 0, SPAN);
    l.size = 0;
    model_put(&l, 4, 0, 2 * PAGE + 77);
    p = pattern(4, 0, l.size);
    if (write(again, p, l.size) != (ssize_t)l.size) {
        die("write after O_TRUNC");
    }
    free(p);
    close(again);
    check(&l, "rewritten after O_TRUNC");

    p = pattern(5, 4 * PAGE + 5, 10);
    put_all(l.fd, p, 10, 4 * PAGE + 5);
    free(p);
    for (size_t i = 2 * PAGE + 77; i < 4 * PAGE + 5; i++) {
        l.model[i] = 0;
    }
    model_put(&l, 5, 4 * PAGE + 5, 10);
    check(&l, "extended past a hole");

    if (fsync(l.fd) != 0) {
        die("fsync");
    }
    unmap_live(&l);
    close(l.fd);
    l.fd = open_or_die(path, O_RDWR);
    map_live(&l);
    check(&l, "mapped again after closing");

    if (unlink(path) != 0) {
        die("unlink");
    }
    expect("unlinked while mapped", "the shared mapping", l.shared, l.model, l.size);
    printf("ok unlinked while mapped\n");
    unmap_live(&l);
    close(l.fd);
    if (access(path, F_OK) == 0) {
        printf("BAD %s is still there after unlink\n", path);
        bad++;
    }
    printf(bad ? "pcache live: %d bad\n" : "pcache live: all ok\n", bad);
    return bad ? 1 : 0;
}

static int fill(const char *path, unsigned seed, uint64_t len) {
    int fd = open_or_die(path, O_WRONLY | O_CREAT | O_TRUNC);
    uint8_t *p = pattern(seed, 0, len);
    size_t done = 0;
    while (done < len) {
        ssize_t w = write(fd, p + done, len - done > 65536 ? 65536 : len - done);
        if (w <= 0) {
            die("write");
        }
        done += (size_t)w;
    }
    free(p);
    close(fd);
    return 0;
}

static int put(const char *path, unsigned seed, uint64_t off, uint64_t n) {
    int fd = open_or_die(path, O_WRONLY);
    uint8_t *p = pattern(seed, off, n);
    put_all(fd, p, n, (off_t)off);
    free(p);
    close(fd);
    return 0;
}

static int mapput(const char *path, unsigned seed, uint64_t off, uint64_t n) {
    int fd = open_or_die(path, O_RDWR);
    struct stat st;
    if (fstat(fd, &st) != 0 || (uint64_t)st.st_size < off + n) {
        die("mapput past the end");
    }
    uint8_t *m = mmap(0, (size_t)st.st_size, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    if (m == MAP_FAILED) {
        die("mmap");
    }
    for (uint64_t i = 0; i < n; i++) {
        m[off + i] = pat(seed, off + i);
    }
    munmap(m, (size_t)st.st_size);
    close(fd);
    return 0;
}

static int trunc_to(const char *path, uint64_t len) {
    if (truncate(path, (off_t)len) != 0) {
        die("truncate");
    }
    return 0;
}

static int swap_in(const char *path, unsigned seed, uint64_t len) {
    char tmp[512];
    snprintf(tmp, sizeof tmp, "%s.new", path);
    fill(tmp, seed, len);
    if (rename(tmp, path) != 0) {
        die("rename");
    }
    return 0;
}

static int sum(const char *path) {
    int fd = open_or_die(path, O_RDONLY);
    struct stat st;
    if (fstat(fd, &st) != 0) {
        die("fstat");
    }
    size_t n = (size_t)st.st_size;
    uint64_t base = 0xcbf29ce484222325ULL;
    uint64_t hm = base, hp = base, hr = base, hv = base;
    if (n > 0) {
        uint8_t *m = mmap(0, n, PROT_READ, MAP_SHARED, fd, 0);
        uint8_t *v = mmap(0, n, PROT_READ, MAP_PRIVATE, fd, 0);
        if (m == MAP_FAILED || v == MAP_FAILED) {
            die("mmap");
        }
        hm = fnv(hm, m, n);
        hv = fnv(hv, v, n);
        munmap(m, n);
        munmap(v, n);
    }
    uint8_t *buf = malloc(n ? n : 1);
    if (!buf) {
        die("malloc");
    }
    size_t got = get_all(fd, buf, n, 0);
    hp = fnv(hp, buf, got);
    if (lseek(fd, 0, SEEK_SET) != 0) {
        die("lseek");
    }
    size_t total = 0;
    for (;;) {
        ssize_t r = read(fd, buf, n - total < CHUNK ? (n - total ? n - total : 1) : CHUNK);
        if (r < 0) {
            die("read");
        }
        if (r == 0) {
            break;
        }
        hr = fnv(hr, buf, (size_t)r);
        total += (size_t)r;
    }
    free(buf);
    close(fd);
    printf("sum size %zu mmap %016llx private %016llx pread %016llx read %016llx\n", n, (unsigned long long)hm, (unsigned long long)hv, (unsigned long long)hp, (unsigned long long)hr);
    return 0;
}

static int timed(const char *path, size_t chunk) {
    int fd = open_or_die(path, O_RDONLY);
    uint8_t *buf = malloc(chunk);
    if (!buf) {
        die("malloc");
    }
    struct timespec a, b;
    clock_gettime(CLOCK_MONOTONIC, &a);
    uint64_t total = 0, h = 0xcbf29ce484222325ULL;
    for (;;) {
        ssize_t r = read(fd, buf, chunk);
        if (r < 0) {
            die("read");
        }
        if (r == 0) {
            break;
        }
        h = fnv(h, buf, (size_t)r);
        total += (uint64_t)r;
    }
    clock_gettime(CLOCK_MONOTONIC, &b);
    long long us = (b.tv_sec - a.tv_sec) * 1000000LL + (b.tv_nsec - a.tv_nsec) / 1000;
    printf("timed %llu bytes in %lld us hash %016llx\n", (unsigned long long)total, us, (unsigned long long)h);
    free(buf);
    close(fd);
    return 0;
}

static uint32_t rnd(uint32_t *s) {
    *s = *s * 1103515245u + 12345u;
    return *s >> 8;
}

static long long since(const struct timespec *a) {
    struct timespec b;
    clock_gettime(CLOCK_MONOTONIC, &b);
    return (b.tv_sec - a->tv_sec) * 1000000LL + (b.tv_nsec - a->tv_nsec) / 1000;
}

static void size_is(int fd, uint64_t want, const char *step) {
    struct stat st;
    if (fstat(fd, &st) != 0) {
        die("fstat");
    }
    if ((uint64_t)st.st_size != want) {
        printf("BAD %s: size %lld, not %llu\n", step, (long long)st.st_size, (unsigned long long)want);
        bad++;
    }
}

static int db(const char *path, unsigned seed, uint64_t pages, uint64_t writes, unsigned hold) {
    int fd = open_or_die(path, O_RDWR | O_CREAT | O_TRUNC);
    uint64_t room = pages * PAGE;
    uint8_t *model = calloc(room, 1), *buf = malloc(2 * PAGE);
    if (!model || !buf) {
        die("malloc");
    }
    uint32_t s = seed;
    uint64_t size = 0, syncs = 0;
    long long wus = 0, sus = 0;
    for (uint64_t k = 0; k < writes; k++) {
        uint64_t at, n;
        unsigned kind = rnd(&s) % 8;
        if (kind == 0 && size + PAGE <= room) {
            at = size;
            n = PAGE;
        } else if (kind == 1) {
            at = rnd(&s) % (room - 200);
            n = 1 + rnd(&s) % 200;
        } else {
            at = (rnd(&s) % pages) * PAGE;
            n = PAGE;
        }
        for (uint64_t i = 0; i < n; i++) {
            buf[i] = (uint8_t)rnd(&s);
        }
        struct timespec a;
        clock_gettime(CLOCK_MONOTONIC, &a);
        put_all(fd, buf, n, (off_t)at);
        wus += since(&a);
        memcpy(model + at, buf, n);
        if (at + n > size) {
            size = at + n;
        }
        if (k % 7 == 0) {
            uint64_t ra = rnd(&s) % size, rn = 1 + rnd(&s) % (2 * PAGE);
            if (rn > size - ra) {
                rn = size - ra;
            }
            get_all(fd, buf, rn, (off_t)ra);
            expect("db", "pread after pwrite", buf, model + ra, rn);
        }
        if (k % 64 == 63) {
            size_is(fd, size, "db while writing");
        }
        if (k % 500 == 499) {
            clock_gettime(CLOCK_MONOTONIC, &a);
            if (fdatasync(fd) != 0) {
                die("fdatasync");
            }
            sus += since(&a);
            syncs++;
        }
    }
    size_is(fd, size, "db at the end");
    uint8_t *all = malloc(size ? size : 1);
    if (!all) {
        die("malloc");
    }
    get_all(fd, all, size, 0);
    expect("db", "read back whole", all, model, size);
    free(all);
    printf("db %llu pwrites, %lld us each, %llu syncs, %lld us each, hash %016llx size %llu\n", (unsigned long long)writes, wus / (long long)(writes ? writes : 1), (unsigned long long)syncs,
           sus / (long long)(syncs ? syncs : 1), (unsigned long long)fnv(0xcbf29ce484222325ULL, model, size), (unsigned long long)size);
    if (hold) {
        printf("db holding %s\n", path);
        sleep(hold);
    }
    close(fd);
    free(model);
    free(buf);
    printf(bad ? "db: %d bad\n" : "db: all ok\n", bad);
    return bad ? 1 : 0;
}

static int ghost(const char *path) {
    int fd = open_or_die(path, O_RDWR | O_CREAT | O_TRUNC);
    uint8_t *p = pattern(21, 0, 40000), *q = pattern(22, 10000, 30000), *got = malloc(40000);
    if (!got) {
        die("malloc");
    }
    put_all(fd, p, 40000, 0);
    if (unlink(path) != 0) {
        die("unlink");
    }
    put_all(fd, q, 30000, 10000);
    memcpy(p + 10000, q, 30000);
    put_all(fd, q, 5000, 50000);
    size_is(fd, 55000, "ghost");
    get_all(fd, got, 40000, 0);
    expect("ghost", "pread after unlink", got, p, 40000);
    close(fd);
    printf(bad ? "ghost: %d bad\n" : "ghost: all ok\n", bad);
    return bad ? 1 : 0;
}

static void want_stat(const char *path, int exists, long long size, unsigned mode, const char *step) {
    struct stat st;
    int r = stat(path, &st);
    if (exists && r != 0) {
        printf("BAD %s: stat %s failed (%d)\n", step, path, errno);
        bad++;
        return;
    }
    if (!exists && (r == 0 || errno != ENOENT)) {
        printf("BAD %s: stat %s found it (%d)\n", step, path, r == 0 ? 0 : errno);
        bad++;
        return;
    }
    if (exists && size >= 0 && st.st_size != size) {
        printf("BAD %s: %s size %lld, not %lld\n", step, path, (long long)st.st_size, size);
        bad++;
    }
    if (exists && mode && (st.st_mode & 07777) != mode) {
        printf("BAD %s: %s mode %o, not %o\n", step, path, st.st_mode & 07777, mode);
        bad++;
    }
}

static long long per(const struct timespec *a, long n) {
    return since(a) / (n ? n : 1);
}

static int names(const char *dir, long n) {
    char deep[512], file[512], miss[512], other[512], made[512], moved[512];
    snprintf(deep, sizeof deep, "%s/a/b/c/d", dir);
    char step[512];
    const char *parts[] = {"/a", "/a/b", "/a/b/c", "/a/b/c/d"};
    mkdir(dir, 0755);
    for (int i = 0; i < 4; i++) {
        snprintf(step, sizeof step, "%s%s", dir, parts[i]);
        if (mkdir(step, 0755) != 0 && errno != EEXIST) {
            die("mkdir");
        }
    }
    snprintf(file, sizeof file, "%s/file.sqlite", deep);
    snprintf(miss, sizeof miss, "%s/file.sqlite-wal", deep);
    snprintf(other, sizeof other, "%s/other", deep);
    snprintf(made, sizeof made, "%s/made", deep);
    snprintf(moved, sizeof moved, "%s/moved", deep);
    int fd = open_or_die(file, O_RDWR | O_CREAT | O_TRUNC);
    uint8_t *p = pattern(31, 0, 5000);
    put_all(fd, p, 5000, 0);
    close(fd);
    struct stat st;
    struct timespec a;
    long long t[11];
    clock_gettime(CLOCK_MONOTONIC, &a);
    for (long i = 0; i < n; i++) {
        if (stat(file, &st) != 0) die("stat");
    }
    t[0] = per(&a, n);
    clock_gettime(CLOCK_MONOTONIC, &a);
    for (long i = 0; i < n; i++) {
        if (stat(miss, &st) == 0) die("stat missing");
    }
    t[1] = per(&a, n);
    clock_gettime(CLOCK_MONOTONIC, &a);
    for (long i = 0; i < n; i++) {
        if (access(file, R_OK) != 0) die("access");
    }
    t[2] = per(&a, n);
    clock_gettime(CLOCK_MONOTONIC, &a);
    for (long i = 0; i < n; i++) {
        if (access(miss, F_OK) == 0) die("access missing");
    }
    t[3] = per(&a, n);
    clock_gettime(CLOCK_MONOTONIC, &a);
    for (long i = 0; i < n; i++) {
        int f = open(file, O_RDONLY | O_CLOEXEC);
        if (f < 0) die("open");
        close(f);
    }
    t[4] = per(&a, n);
    clock_gettime(CLOCK_MONOTONIC, &a);
    for (long i = 0; i < n; i++) {
        if (open(miss, O_RDONLY | O_CLOEXEC) >= 0) die("open missing");
    }
    t[5] = per(&a, n);
    if (chdir(deep) != 0) die("chdir");
    clock_gettime(CLOCK_MONOTONIC, &a);
    for (long i = 0; i < n; i++) {
        if (stat("file.sqlite", &st) != 0) die("relative stat");
    }
    t[6] = per(&a, n);
    long long mk = 0, rm = 0, cr = 0, ul = 0;
    for (long i = 0; i < n; i++) {
        clock_gettime(CLOCK_MONOTONIC, &a);
        if (mkdir(made, 0700) != 0) die("mkdir made");
        mk += since(&a);
        if (i % 16 == 0) want_stat(made, 1, -1, 0700, "after mkdir");
        clock_gettime(CLOCK_MONOTONIC, &a);
        if (rmdir(made) != 0) die("rmdir made");
        rm += since(&a);
        if (i % 16 == 0) want_stat(made, 0, -1, 0, "after rmdir");
        clock_gettime(CLOCK_MONOTONIC, &a);
        int f = open(other, O_RDWR | O_CREAT | O_EXCL | O_CLOEXEC, 0640);
        if (f < 0) die("create other");
        cr += since(&a);
        if (i % 16 == 0) {
            want_stat(other, 1, 0, 0640, "after create");
            put_all(f, p, 777, 0);
            want_stat(other, 1, 777, 0640, "after write");
            if (ftruncate(f, 100) != 0) die("ftruncate");
            want_stat(other, 1, 100, 0640, "after ftruncate");
            if (fchmod(f, 0600) != 0) die("fchmod");
            want_stat(other, 1, 100, 0600, "after fchmod");
            if (rename(other, moved) != 0) die("rename");
            want_stat(other, 0, -1, 0, "rename source");
            want_stat(moved, 1, 100, 0600, "rename target");
            if (rename(moved, other) != 0) die("rename back");
            want_stat(moved, 0, -1, 0, "rename back source");
        }
        close(f);
        clock_gettime(CLOCK_MONOTONIC, &a);
        if (unlink(other) != 0) die("unlink other");
        ul += since(&a);
        if (i % 16 == 0) want_stat(other, 0, -1, 0, "after unlink");
    }
    want_stat(file, 1, 5000, 0, "file at the end");
    if (chdir("/") != 0) die("chdir back");
    printf("names stat %lld us, missing %lld us, access %lld us, access missing %lld us, open+close %lld us, open missing %lld us, relative stat %lld us, mkdir %lld us, rmdir %lld us, create %lld us, unlink %lld us\n", t[0], t[1], t[2], t[3], t[4], t[5], t[6], mk / n, rm / n, cr / n, ul / n);
    printf(bad ? "names: %d bad\n" : "names: all ok\n", bad);
    return bad ? 1 : 0;
}

static void size_and_end(int fd, uint64_t want, const char *step) {
    size_is(fd, want, step);
    off_t end = lseek(fd, 0, SEEK_END);
    if (end != (off_t)want) {
        printf("BAD %s: SEEK_END %lld, not %llu\n", step, (long long)end, (unsigned long long)want);
        bad++;
    }
}

static int alarm_fd = -1;
static volatile long alarms;

static void on_alarm(int sig) {
    (void)sig;
    if (alarm_fd >= 0 && write(alarm_fd, "a", 1) == 1) {
        alarms++;
    }
}

static uint64_t ticking_writes(int ds, int restart) {
    struct sigaction sa;
    memset(&sa, 0, sizeof sa);
    sa.sa_handler = on_alarm;
    sa.sa_flags = restart ? SA_RESTART : 0;
    sigaction(SIGALRM, &sa, 0);
    struct itimerval it = {{0, 20000}, {0, 20000}};
    setitimer(ITIMER_REAL, &it, 0);
    uint64_t done = 0;
    for (int k = 0; k < 100; k++) {
        ssize_t r = write(ds, "tick line\n", 10);
        if (r == -1 && errno == EINTR) {
            k--;
            continue;
        }
        if (r != 10) {
            printf("BAD append: a write under signals gave %zd\n", r);
            bad++;
            break;
        }
        done += 10;
    }
    struct itimerval off = {{0, 0}, {0, 0}};
    setitimer(ITIMER_REAL, &off, 0);
    signal(SIGALRM, SIG_IGN);
    return done;
}

static int append(const char *path, long n) {
    int fd = open_or_die(path, O_RDWR | O_CREAT | O_TRUNC);
    uint8_t buf[400];
    uint64_t size = 0, h = 0xcbf29ce484222325ULL;
    struct timespec a;
    clock_gettime(CLOCK_MONOTONIC, &a);
    for (long k = 0; k < n; k++) {
        size_t len = 1 + (size_t)(k * 37) % 300;
        for (size_t i = 0; i < len; i++) {
            buf[i] = pat((unsigned)k, i);
        }
        put_all(fd, buf, len, (off_t)size);
        h = fnv(h, buf, len);
        size += len;
        if (k % 97 == 0) {
            size_and_end(fd, size, "append while writing");
        }
        if (k % 89 == 0) {
            struct stat ps;
            if (stat(path, &ps) != 0 || (uint64_t)ps.st_size != size) {
                printf("BAD append: stat by path gave %lld, not %llu\n", (long long)ps.st_size, (unsigned long long)size);
                bad++;
            }
        }
    }
    long long us = per(&a, n);
    size_and_end(fd, size, "append at the end");
    close(fd);
    struct stat st;
    if (stat(path, &st) != 0 || (uint64_t)st.st_size != size) {
        printf("BAD append: stat after close gave %lld, not %llu\n", (long long)st.st_size, (unsigned long long)size);
        bad++;
    }
    fd = open_or_die(path, O_RDONLY);
    uint8_t *all = malloc(size + 1);
    if (!all) {
        die("malloc");
    }
    if (get_all(fd, all, size + 1, 0) != size || fnv(0xcbf29ce484222325ULL, all, size) != h) {
        printf("BAD append: the file read back differs\n");
        bad++;
    }
    close(fd);
    int ds = open_or_die(path, O_WRONLY | O_APPEND | O_DSYNC);
    struct timespec b;
    clock_gettime(CLOCK_MONOTONIC, &b);
    for (int k = 0; k < 20; k++) {
        if (write(ds, "dsync line\n", 11) != 11) {
            die("O_DSYNC write");
        }
    }
    long long dus = per(&b, 20);
    size += 220;
    char side[512];
    snprintf(side, sizeof side, "%s.alarm", path);
    alarm_fd = open_or_die(side, O_WRONLY | O_CREAT | O_TRUNC | O_APPEND | O_DSYNC);
    size += ticking_writes(ds, 1);
    size += ticking_writes(ds, 0);
    close(alarm_fd);
    alarm_fd = -1;
    struct stat ss;
    if (stat(side, &ss) != 0 || ss.st_size != alarms) {
        printf("BAD append: the alarm file has %lld bytes, not %ld\n", (long long)ss.st_size, alarms);
        bad++;
    }
    unlink(side);
    close(ds);
    fd = open_or_die(path, O_RDWR);
    memset(buf, 'v', 50);
    struct iovec v = {buf, 50};
    if (syscall(SYS_pwritev2, fd, &v, 1, (long)size, 0L, 2L) != 50) {
        die("pwritev2 RWF_DSYNC");
    }
    size += 50;
    put_all(fd, buf, 10, (off_t)size);
    if (sync_file_range(fd, 0, 0, 7) != 0) {
        die("sync_file_range");
    }
    size += 10;
    size_and_end(fd, size, "append after synced writes");
    sync();
    if (syncfs(fd) != 0) {
        die("syncfs");
    }
    close(fd);
    if (stat(path, &st) != 0 || (uint64_t)st.st_size != size) {
        printf("BAD append: stat after sync gave %lld, not %llu\n", (long long)st.st_size, (unsigned long long)size);
        bad++;
    }
    free(all);
    printf("append %ld writes, %lld us each, O_DSYNC %lld us each, size %llu, %ld alarms\n", n, us, dus, (unsigned long long)size, alarms);
    printf(bad ? "append: %d bad\n" : "append: all ok\n", bad);
    return bad ? 1 : 0;
}

struct lane {
    char path[480];
    long n;
    long long us;
    int bad;
};

static void *fsync_lane(void *arg) {
    struct lane *l = arg;
    int fd = open_or_die(l->path, O_RDWR | O_CREAT | O_TRUNC);
    uint8_t page[PAGE];
    struct timespec a;
    clock_gettime(CLOCK_MONOTONIC, &a);
    for (long k = 0; k < l->n; k++) {
        memset(page, (int)(k & 0xff), PAGE);
        put_all(fd, page, PAGE, (off_t)((k % 8) * PAGE));
        if (fsync(fd) != 0) {
            l->bad++;
        }
    }
    l->us = since(&a);
    close(fd);
    return 0;
}

static int txn(const char *dir, long n) {
    char db_path[480], j_path[480], tmp_path[480], target[480];
    snprintf(db_path, sizeof db_path, "%s/txn.db", dir);
    snprintf(j_path, sizeof j_path, "%s/txn.db-journal", dir);
    snprintf(tmp_path, sizeof tmp_path, "%s/txn.json.tmp", dir);
    snprintf(target, sizeof target, "%s/txn.json", dir);
    int db = open_or_die(db_path, O_RDWR | O_CREAT | O_TRUNC);
    uint8_t page[PAGE], back[PAGE];
    memset(page, 0, PAGE);
    for (int i = 0; i < 16; i++) {
        put_all(db, page, PAGE, (off_t)i * PAGE);
    }
    if (fsync(db) != 0) {
        die("fsync db");
    }
    long long jus = 0, dus = 0, cus = 0, rus = 0, wus = 0;
    struct timespec a;
    for (long k = 0; k < n; k++) {
        int j = open_or_die(j_path, O_RDWR | O_CREAT | O_TRUNC);
        memset(page, 'j', PAGE);
        put_all(j, page, 512, 0);
        put_all(j, page, PAGE, 512);
        clock_gettime(CLOCK_MONOTONIC, &a);
        if (fsync(j) != 0) {
            die("fsync journal");
        }
        jus += since(&a);
        close(j);
        memset(page, (int)(k & 0xff), PAGE);
        put_all(db, page, PAGE, (off_t)((k % 16) * PAGE));
        put_all(db, page, 100, 0);
        clock_gettime(CLOCK_MONOTONIC, &a);
        if (fsync(db) != 0) {
            die("fsync db");
        }
        dus += since(&a);
        if (unlink(j_path) != 0) {
            die("unlink journal");
        }
        clock_gettime(CLOCK_MONOTONIC, &a);
        if (fsync(db) != 0) {
            die("fsync clean db");
        }
        cus += since(&a);
        if (k % 4 == 0) {
            clock_gettime(CLOCK_MONOTONIC, &a);
            int t = open_or_die(tmp_path, O_WRONLY | O_CREAT | O_TRUNC);
            char line[64];
            int len = snprintf(line, sizeof line, "{\"k\": %ld}\n", k);
            put_all(t, (const uint8_t *)line, (size_t)len, 0);
            if (fsync(t) != 0) {
                die("fsync tmp");
            }
            close(t);
            wus += since(&a);
            clock_gettime(CLOCK_MONOTONIC, &a);
            if (rename(tmp_path, target) != 0) {
                die("rename");
            }
            rus += since(&a);
        }
    }
    for (long k = n > 16 ? n - 16 : 0; k < n; k++) {
        get_all(db, back, PAGE, (off_t)((k % 16) * PAGE));
        memset(page, (int)(k & 0xff), PAGE);
        if (k % 16 != 0 && memcmp(back, page, PAGE) != 0) {
            printf("BAD txn: db page %ld differs\n", k % 16);
            bad++;
        }
    }
    close(db);
    struct stat st;
    if (stat(j_path, &st) == 0) {
        printf("BAD txn: the journal is still there\n");
        bad++;
    }
    struct lane lanes[3];
    pthread_t th[3];
    clock_gettime(CLOCK_MONOTONIC, &a);
    for (int i = 0; i < 3; i++) {
        snprintf(lanes[i].path, sizeof lanes[i].path, "%s/lane%d", dir, i);
        lanes[i].n = n;
        lanes[i].bad = 0;
        pthread_create(&th[i], 0, fsync_lane, &lanes[i]);
    }
    for (int i = 0; i < 3; i++) {
        pthread_join(th[i], 0);
        bad += lanes[i].bad;
        unlink(lanes[i].path);
    }
    long long tus = since(&a);
    unlink(target);
    unlink(db_path);
    long q = (n + 3) / 4;
    printf("txn %ld: journal fsync %lld us, db fsync %lld us, clean fsync %lld us, small file write+fsync %lld us, rename %lld us, 3 threads x %ld fsyncs %lld us each\n", n, jus / n, dus / n, cus / n, wus / q, rus / q, n, tus / (3 * n));
    printf(bad ? "txn: %d bad\n" : "txn: all ok\n", bad);
    return bad ? 1 : 0;
}

int main(int argc, char **argv) {
    setvbuf(stdout, 0, _IONBF, 0);
    if (argc >= 3 && strcmp(argv[1], "live") == 0) {
        return live(argv[2]);
    }
    if (argc == 5 && strcmp(argv[1], "fill") == 0) {
        return fill(argv[2], (unsigned)atoi(argv[3]), strtoull(argv[4], 0, 10));
    }
    if (argc == 6 && strcmp(argv[1], "put") == 0) {
        return put(argv[2], (unsigned)atoi(argv[3]), strtoull(argv[4], 0, 10), strtoull(argv[5], 0, 10));
    }
    if (argc == 6 && strcmp(argv[1], "mapput") == 0) {
        return mapput(argv[2], (unsigned)atoi(argv[3]), strtoull(argv[4], 0, 10), strtoull(argv[5], 0, 10));
    }
    if (argc == 4 && strcmp(argv[1], "trunc") == 0) {
        return trunc_to(argv[2], strtoull(argv[3], 0, 10));
    }
    if (argc == 5 && strcmp(argv[1], "swap") == 0) {
        return swap_in(argv[2], (unsigned)atoi(argv[3]), strtoull(argv[4], 0, 10));
    }
    if (argc == 3 && strcmp(argv[1], "sum") == 0) {
        return sum(argv[2]);
    }
    if ((argc == 3 || argc == 4) && strcmp(argv[1], "time") == 0) {
        size_t chunk = argc == 4 ? strtoull(argv[3], 0, 10) : 65536;
        return chunk ? timed(argv[2], chunk) : 2;
    }
    if (argc == 7 && strcmp(argv[1], "db") == 0) {
        return db(argv[2], (unsigned)atoi(argv[3]), strtoull(argv[4], 0, 10), strtoull(argv[5], 0, 10), (unsigned)atoi(argv[6]));
    }
    if (argc == 3 && strcmp(argv[1], "ghost") == 0) {
        return ghost(argv[2]);
    }
    if (argc == 4 && strcmp(argv[1], "append") == 0) {
        return append(argv[2], strtol(argv[3], 0, 10));
    }
    if (argc == 4 && strcmp(argv[1], "txn") == 0) {
        return txn(argv[2], strtol(argv[3], 0, 10));
    }
    if (argc == 4 && strcmp(argv[1], "names") == 0) {
        return names(argv[2], strtol(argv[3], 0, 10));
    }
    fprintf(stderr, "usage: pcachetest live|fill|put|mapput|trunc|swap|sum|time|db|ghost PATH ...\n");
    return 2;
}
