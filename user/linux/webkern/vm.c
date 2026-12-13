#include "common.h"

#include <sys/resource.h>

#ifndef MAP_FIXED_NOREPLACE
#define MAP_FIXED_NOREPLACE 0x100000
#endif

#define GB (1ul << 30)
#define MB (1ul << 20)

static int all_zero(const char *p, size_t n) {
    for (size_t i = 0; i < n; i++)
        if (p[i]) return 0;
    return 1;
}

static void reservations(void) {
    long before = free_kib();
    void *none = mmap(NULL, 64 * GB, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_NORESERVE, -1, 0);
    check(none != MAP_FAILED, "reserve 64 GiB PROT_NONE|MAP_NORESERVE");
    void *rw = mmap(NULL, 64 * GB, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_NORESERVE, -1, 0);
    check(rw != MAP_FAILED, "reserve 64 GiB PROT_READ|PROT_WRITE|MAP_NORESERVE, as bmalloc does");
    long cost = before - free_kib();
    check(cost < 4096, "128 GiB of untouched reservations cost %ld KiB", cost);
    if (rw != MAP_FAILED) {
        char *p = rw;
        long b2 = free_kib();
        for (int i = 0; i < 64; i++) p[(size_t)i * GB + 12345] = (char)i;
        long used = b2 - free_kib();
        int ok = 1;
        for (int i = 0; i < 64; i++) ok = ok && p[(size_t)i * GB + 12345] == (char)i;
        check(ok && used < 64 * 4 + 2048, "touch one page in each of the 64 GiB: %ld KiB used", used);
        munmap(rw, 64 * GB);
    }
    if (none != MAP_FAILED) munmap(none, 64 * GB);
    long after = before - free_kib();
    check(after < 4096, "unmapping gives it all back (%ld KiB still used)", after);
}

static void gigacage(void) {
    size_t cage = 32 * GB, align = 32 * GB, runway = 16 * GB;
    char *raw = mmap(NULL, cage + runway + align, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_NORESERVE, -1, 0);
    check(raw != MAP_FAILED, "reserve %lu GiB for a 32 GiB-aligned cage and runway", (cage + runway + align) / GB);
    if (raw == MAP_FAILED) return;
    char *base = (char *)(((uintptr_t)raw + align - 1) & ~(uintptr_t)(align - 1));
    int ok = 1;
    if (base > raw) ok = munmap(raw, base - raw) == 0;
    char *end = base + cage + runway, *rend = raw + cage + runway + align;
    if (rend > end) ok = ok && munmap(end, rend - end) == 0;
    check(ok, "trim the reservation to the aligned cage at %p", (void *)base);
    char *fixed = mmap(base, 64 * MB, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED | MAP_NORESERVE, -1, 0);
    check(fixed == base, "MAP_FIXED 64 MiB RW at the start of the cage");
    char *mid = base + 20 * GB;
    check(mprotect(mid, 8 * MB, PROT_READ | PROT_WRITE) == 0, "commit 8 MiB in the middle of the cage with mprotect");
    memset(mid, 0x5a, 8 * MB);
    check(mid[8 * MB - 1] == 0x5a, "the committed range holds data");
    long b = free_kib();
    check(madvise(mid, 8 * MB, MADV_DONTNEED) == 0, "MADV_DONTNEED the 8 MiB");
    long given = free_kib() - b;
    check(all_zero(mid, 8 * MB), "MADV_DONTNEED pages read back as zero");
    check(given > 6 * 1024, "MADV_DONTNEED returned %ld KiB", given);
    memset(mid, 0x33, 4 * MB);
    check(madvise(mid, 4 * MB, MADV_FREE) == 0, "MADV_FREE");
    int kept_or_zero = 1;
    for (size_t i = 0; i < 4 * MB; i += 4096) kept_or_zero = kept_or_zero && (mid[i] == 0x33 || mid[i] == 0);
    check(kept_or_zero, "MADV_FREE pages read as before or as zero");
    mid[0] = 1;
    check(mid[0] == 1, "a write after MADV_FREE sticks");
    check(mprotect(mid, 8 * MB, PROT_NONE) == 0, "decommit back to PROT_NONE");
    char *run = base + cage;
    check(madvise(run, 4096, MADV_DONTNEED) == 0, "MADV_DONTNEED on PROT_NONE runway pages is accepted");
    errno = 0;
    char *nr = mmap(base, 4096, PROT_READ, MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED_NOREPLACE, -1, 0);
    check(nr == MAP_FAILED && errno == EEXIST, "MAP_FIXED_NOREPLACE over the cage gives EEXIST");
    check(madvise(base, 4096, MADV_WILLNEED) == 0, "MADV_WILLNEED");
    munmap(base, cage + runway);
}

static void address_space(void) {
    void *got[512];
    int n = 0;
    long before = free_kib();
    long t0 = now_ms();
    while (n < 512) {
        void *p = mmap(NULL, 8 * GB, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_NORESERVE, -1, 0);
        if (p == MAP_FAILED) break;
        got[n++] = p;
    }
    long cost = before - free_kib();
    note("a process can reserve %d GiB of address space in 8 GiB pieces (%ld ms, %ld KiB)", n * 8, now_ms() - t0, cost);
    check(n * 8 >= 120, "at least 120 GiB of address space for JavaScriptCore's cages (%d GiB)", n * 8);
    for (int i = 0; i < n; i++) munmap(got[i], 8 * GB);
    void *one = mmap(NULL, 200 * GB, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_NORESERVE, -1, 0);
    check(one != MAP_FAILED, "one 200 GiB PROT_NONE reservation");
    if (one != MAP_FAILED) munmap(one, 200 * GB);
}

static void remapping(void) {
    char *a = mmap(NULL, MB, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    for (size_t i = 0; i < MB; i += 4096) a[i] = (char)(i >> 12);
    char *b = mremap(a, MB, 100 * MB, MREMAP_MAYMOVE);
    int ok = b != MAP_FAILED;
    for (size_t i = 0; ok && i < MB; i += 4096) ok = b[i] == (char)(i >> 12);
    check(ok, "mremap MREMAP_MAYMOVE grows 1 MiB to 100 MiB and keeps the data");
    if (b == MAP_FAILED) return;
    b[100 * MB - 1] = 7;
    check(b[100 * MB - 1] == 7 && b[50 * MB] == 0, "the grown part is zeroed and usable");
    char *c = mremap(b, 100 * MB, 2 * MB, 0);
    check(c == b, "mremap shrinks in place");
    char *target = mmap(NULL, 4 * MB, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    char *d = mremap(c, 2 * MB, 2 * MB, MREMAP_MAYMOVE | MREMAP_FIXED, target + MB);
    check(d == target + MB && d[4096] == 1, "mremap MREMAP_FIXED moves to a chosen address");
    errno = 0;
    check(mremap(d, 2 * MB, 64 * MB, 0) == MAP_FAILED && errno == ENOMEM, "mremap without MAYMOVE into a taken range gives ENOMEM");
    munmap(target, 4 * MB);
}

static void many_ranges(void) {
    size_t pages = 20000;
    char *m = mmap(NULL, pages * 4096, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    long t0 = now_ms();
    int ok = 1;
    for (size_t i = 0; i < pages && ok; i += 2) ok = mprotect(m + i * 4096, 4096, PROT_NONE) == 0;
    long split = now_ms() - t0;
    check(ok, "split one mapping into %zu ranges with mprotect (%ld ms)", pages, split);
    t0 = now_ms();
    for (size_t i = 1; i < pages; i += 2) m[i * 4096] = 1;
    for (size_t i = 0; i < pages && ok; i += 2) ok = mprotect(m + i * 4096, 4096, PROT_READ | PROT_WRITE) == 0;
    check(ok && now_ms() - t0 < 30000, "join them again (%ld ms)", now_ms() - t0);
    munmap(m, pages * 4096);
}

static volatile char *deep_end;

static int recurse(int depth) {
    volatile char frame[4096];
    frame[0] = (char)depth;
    frame[4095] = (char)depth;
    deep_end = frame;
    if (depth == 0) return frame[0];
    return recurse(depth - 1) + frame[4095] * 0;
}

static void *stack_thread(void *arg) {
    pthread_attr_t a;
    void *addr = NULL;
    size_t size = 0;
    pthread_getattr_np(pthread_self(), &a);
    pthread_attr_getstack(&a, &addr, &size);
    char here;
    int inside = (char *)&here > (char *)addr && (char *)&here < (char *)addr + size;
    long *res = arg;
    res[0] = (long)size;
    res[1] = inside;
    res[2] = recurse((int)(size / 4096) - 64) == 0;
    return NULL;
}

static void stacks(void) {
    pthread_attr_t a;
    void *addr = NULL;
    size_t size = 0;
    check(pthread_getattr_np(pthread_self(), &a) == 0 && pthread_attr_getstack(&a, &addr, &size) == 0, "pthread_getattr_np on the main thread");
    char here;
    int inside = (char *)&here > (char *)addr && (char *)&here < (char *)addr + size;
    check(size >= 512 * 1024 && inside, "the main thread's stack is %zu KiB and holds the current frame, as JavaScriptCore's stack bounds need", size / 1024);
    struct rlimit rl;
    getrlimit(RLIMIT_STACK, &rl);
    note("RLIMIT_STACK %llu KiB", (unsigned long long)rl.rlim_cur / 1024);
    size_t want = 4 * MB;
    if (rl.rlim_cur != RLIM_INFINITY && rl.rlim_cur < want + 256 * 1024) want = rl.rlim_cur > 512 * 1024 ? rl.rlim_cur - 256 * 1024 : 256 * 1024;
    check(recurse((int)(want / 4096) - 16) == 0, "the main thread recurses through %zu KiB of stack", want / 1024);
    pthread_attr_t ta;
    pthread_attr_init(&ta);
    pthread_attr_setstacksize(&ta, 8 * MB);
    pthread_t t;
    long res[3] = {0};
    check(pthread_create(&t, &ta, stack_thread, res) == 0 && pthread_join(t, NULL) == 0, "a thread with an 8 MiB stack");
    check(res[0] >= (long)(8 * MB) && res[1] && res[2], "its stack is %ld KiB, holds its frames and can be used to the end", res[0] / 1024);
}

static void sizes_and_rss(void) {
    long r0 = rss_kib();
    char *m = mmap(NULL, 32 * MB, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    memset(m, 1, 16 * MB);
    long r1 = rss_kib();
    check(r0 > 0 && r1 - r0 >= 15 * 1024 && r1 - r0 < 20 * 1024, "/proc/self/statm resident size grows by the 16 MiB touched (%ld KiB)", r1 - r0);
    madvise(m, 16 * MB, MADV_DONTNEED);
    long r2 = rss_kib();
    check(r1 - r2 >= 15 * 1024, "and shrinks after MADV_DONTNEED (%ld KiB)", r1 - r2);
    munmap(m, 32 * MB);
    errno = 0;
    check(madvise((void *)0x1000, 4096, MADV_DONTNEED) != 0 && errno == ENOMEM, "madvise on unmapped memory gives ENOMEM");
    char *d = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    errno = 0;
    int r = madvise(d, 4096, MADV_DONTDUMP);
    check(r == 0 || errno == EINVAL, "MADV_DONTDUMP succeeds or fails cleanly");
    r = madvise(d, 4096, MADV_DODUMP);
    check(r == 0 || errno == EINVAL, "MADV_DODUMP succeeds or fails cleanly");
    munmap(d, 4096);
}

void test_vm(void) {
    reservations();
    gigacage();
    address_space();
    remapping();
    many_ranges();
    stacks();
    sizes_and_rss();
}
