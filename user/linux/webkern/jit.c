#include "common.h"

#if defined(__aarch64__)
#define ADD_IMM(n) (0x11000000u | ((uint32_t)(n) << 10))
#define RET 0xd65f03c0u
#define CODE_LEN 8
#else
// x86_64: add edi, imm32; mov eax, edi; ret
#define CODE_LEN 9
#endif
#define ROUNDS 3000

typedef int (*fn)(int);

#if defined(__aarch64__)
static unsigned long ctr_el0(void) {
    unsigned long v;
    __asm__ volatile("mrs %0, ctr_el0" : "=r"(v));
    return v;
}
#endif

#if defined(__aarch64__)
static void sync_code(void *exec_at, void *write_at, size_t len) {
    unsigned long ctr = ctr_el0();
    size_t dline = 4u << ((ctr >> 16) & 15), iline = 4u << (ctr & 15);
    uintptr_t w = (uintptr_t)write_at, x = (uintptr_t)exec_at;
    for (uintptr_t a = w & ~(dline - 1); a < w + len; a += dline) __asm__ volatile("dc cvau, %0" ::"r"(a) : "memory");
    __asm__ volatile("dsb ish" ::: "memory");
    for (uintptr_t a = x & ~(iline - 1); a < x + len; a += iline) __asm__ volatile("ic ivau, %0" ::"r"(a) : "memory");
    __asm__ volatile("dsb ish\nisb" ::: "memory");
}

static void emit(uint8_t *at, int imm) {
    uint32_t *w = (uint32_t *)at;
    w[0] = ADD_IMM(imm);
    w[1] = RET;
}
#else
// x86_64 caches are coherent with the store stream; completing the store
// with an mfence before the fetch is the whole sync.
static void sync_code(void *exec_at, void *write_at, size_t len) {
    (void)exec_at;
    (void)write_at;
    (void)len;
    __asm__ volatile("mfence" ::: "memory");
}

static void emit(uint8_t *at, int imm) {
    at[0] = 0x81;
    at[1] = 0xC7; // add edi, imm32
    at[2] = (uint8_t)imm;
    at[3] = (uint8_t)(imm >> 8);
    at[4] = (uint8_t)(imm >> 16);
    at[5] = (uint8_t)(imm >> 24);
    at[6] = 0x89;
    at[7] = 0xF8; // mov eax, edi
    at[8] = 0xC3; // ret
}
#endif

static void toggling(void) {
#if defined(__aarch64__)
    unsigned long ctr = ctr_el0();
    check(ctr != 0, "CTR_EL0 reads from EL0 (%#lx, I-line %u, D-line %u)", ctr, 4u << (ctr & 15), 4u << ((ctr >> 16) & 15));
#endif
    uint8_t *code = mmap(NULL, 65536, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    check(code != MAP_FAILED, "mmap RW for code");
    if (code == MAP_FAILED) return;
    emit(code, 1);
    check(mprotect(code, 65536, PROT_READ | PROT_EXEC) == 0, "mprotect RW to RX");
    __builtin___clear_cache((char *)code, (char *)(code + 2));
    check(((fn)code)(41) == 42, "run the generated add #1");
    check(mprotect(code, 65536, PROT_READ | PROT_WRITE) == 0, "mprotect RX back to RW");
    emit(code, 2);
    check(mprotect(code, 65536, PROT_READ | PROT_EXEC) == 0, "and to RX again");
    sync_code(code, code, CODE_LEN);
    check(((fn)code)(41) == 43, "the patched add #2 runs after the cache sync from user space");
    uint8_t *far = code + 16000;
    mprotect(code, 65536, PROT_READ | PROT_WRITE);
    emit(far, 9);
    mprotect(code, 65536, PROT_READ | PROT_EXEC);
    __builtin___clear_cache((char *)far, (char *)(far + 2));
    check(((fn)far)(1) == 10, "code deeper in the region runs too");
    errno = 0;
    check(mprotect(code, 65536, PROT_READ | PROT_WRITE | PROT_EXEC) == 0, "mprotect PROT_READ|PROT_WRITE|PROT_EXEC in a program marked for JIT");
    munmap(code, 65536);

    uint8_t *res = mmap(NULL, 1 << 24, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_NORESERVE, -1, 0);
    check(res != MAP_FAILED, "reserve 16 MiB PROT_NONE for a code pool");
    if (res != MAP_FAILED) {
        uint8_t *page = res + (5 << 20);
        int ok = mprotect(page, 4096, PROT_READ | PROT_WRITE) == 0;
        if (ok) emit(page, 5);
        ok = ok && mprotect(page, 4096, PROT_READ | PROT_EXEC) == 0;
        if (ok) __builtin___clear_cache((char *)page, (char *)(page + 2));
        check(ok && ((fn)page)(5) == 10, "commit a page of the reservation RW, then RX, and run it");
        munmap(res, 1 << 24);
    }
}

struct cross {
    uint8_t *exec_at;
    uint8_t *write_at;
    int dual;
    atomic_int round;
    atomic_int done;
    int wrong;
    int core;
};

static void *runner(void *arg) {
    struct cross *c = arg;
    if (c->core >= 0) pin(c->core);
    for (int r = 1; r <= ROUNDS; r++) {
        while (atomic_load(&c->round) < r) {}
        if (atomic_load(&c->round) > ROUNDS) break;
        int got = ((fn)c->exec_at)(1000);
        if (got != 1000 + (r % 4000)) c->wrong++;
        atomic_store(&c->done, r);
    }
    return NULL;
}

static int cross_core(struct cross *c) {
    int spread = cores() >= 3;
    if (spread) pin(1);
    c->core = spread ? 2 : -1;
    pthread_t t;
    pthread_create(&t, NULL, runner, c);
    int ok = 1;
    long give_up = now_ms() + 30000;
    for (int r = 1; r <= ROUNDS && ok; r++) {
        if (!c->dual) ok = mprotect(c->write_at, 4096, PROT_READ | PROT_WRITE) == 0;
        emit(c->write_at, r % 4000);
        if (!c->dual) ok = ok && mprotect(c->write_at, 4096, PROT_READ | PROT_EXEC) == 0;
        sync_code(c->exec_at, c->write_at, CODE_LEN);
        atomic_store(&c->round, r);
        long spins = 0;
        while (atomic_load(&c->done) < r)
            if ((++spins & 0xfffff) == 0 && now_ms() > give_up) {
                ok = 0;
                break;
            }
    }
    if (ok) pthread_join(t, NULL);
    else atomic_store(&c->round, ROUNDS + 1);
    cpu_set_t all;
    CPU_ZERO(&all);
    for (int i = 0; i < 8; i++) CPU_SET(i, &all);
    sched_setaffinity(0, sizeof all, &all);
    return ok;
}

static void across_cores(void) {
    uint8_t *code = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    emit(code, 0);
    mprotect(code, 4096, PROT_READ | PROT_EXEC);
    struct cross c = { .exec_at = code, .write_at = code, .dual = 0 };
    long t0 = now_ms();
    int ok = cross_core(&c);
    check(ok && c.wrong == 0, "%d rewrites on one core each run right away on core %d (%d wrong, %ld ms)", ROUNDS, c.core, c.wrong, now_ms() - t0);
    munmap(code, 4096);
}

static void dual_mapping(void) {
    int fd = memfd_create("jit", MFD_CLOEXEC);
    check(fd >= 0 && ftruncate(fd, 1 << 20) == 0, "memfd for a dual-mapped code pool");
    uint8_t *rw = mmap(NULL, 1 << 20, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    check(rw != MAP_FAILED, "map it once RW");
    uint8_t *rx = mmap(NULL, 1 << 20, PROT_READ | PROT_EXEC, MAP_SHARED, fd, 0);
    check(rx != MAP_FAILED, "map it again RX");
    if (rw == MAP_FAILED || rx == MAP_FAILED) {
        close(fd);
        return;
    }
    check(rw != rx, "the two views are at different addresses");
    emit(rw + 1024, 3);
    sync_code(rx + 1024, rw + 1024, CODE_LEN);
    check(((fn)(rx + 1024))(4) == 7, "code written through the RW view runs from the RX view");
    emit(rw + 1024, 30);
    sync_code(rx + 1024, rw + 1024, CODE_LEN);
    check(((fn)(rx + 1024))(4) == 34, "a patch through the RW view runs from the RX view");
    struct cross c = { .exec_at = rx + 2048, .write_at = rw + 2048, .dual = 1 };
    emit(c.write_at, 0);
    long t0 = now_ms();
    int ok = cross_core(&c);
    check(ok && c.wrong == 0, "%d patches through the RW view run at once on core %d (%d wrong, %ld ms)", ROUNDS, c.core, c.wrong, now_ms() - t0);
    munmap(rw, 1 << 20);
    munmap(rx, 1 << 20);
    close(fd);
}

static void jsc_pool(void) {
    size_t size = 512ul << 20;
    void *pool = mmap(NULL, size + 2 * 4096, PROT_READ | PROT_WRITE | PROT_EXEC, MAP_PRIVATE | MAP_ANONYMOUS | MAP_NORESERVE, -1, 0);
    check(pool != MAP_FAILED, "JSC's Linux JIT pool: 512 MiB PROT_READ|PROT_WRITE|PROT_EXEC, MAP_NORESERVE, in a program marked for JIT");
    if (pool == MAP_FAILED) return;
    uint8_t *at = (uint8_t *)pool + 4096 + (300 << 20);
    emit(at, 11);
    __builtin___clear_cache((char *)at, (char *)(at + 2));
    check(((fn)at)(1) == 12, "JSC's RWX JIT pool runs code written in place");
    emit(at, 12);
    __builtin___clear_cache((char *)at, (char *)(at + 2));
    check(((fn)at)(1) == 13, "and runs it again after an in-place patch");
    munmap(pool, size + 2 * 4096);
}

#if defined(__aarch64__)
static void zva(void) {
    unsigned long dczid;
    __asm__ volatile("mrs %0, dczid_el0" : "=r"(dczid));
    if (dczid & 16) {
        note("DC ZVA is prohibited (DCZID_EL0 %#lx)", dczid);
        return;
    }
    size_t block = 4u << (dczid & 15);
    char *m = aligned_alloc(4096, 4096);
    memset(m, 0x55, 4096);
    __asm__ volatile("dc zva, %0" ::"r"(m + block) : "memory");
    int ok = 1;
    for (size_t i = 0; i < 4096; i++)
        if (m[i] != ((i >= block && i < 2 * block) ? 0 : 0x55)) ok = 0;
    check(ok, "DC ZVA zeroes one %zu-byte block from EL0", block);
    free(m);
}
#else
static void zva(void) {
    note("x86 has no DC ZVA; fresh page zeroing is covered by the touch tests");
}
#endif

static void unmarked(void) {
    char path[PATH_MAX];
    snprintf(path, sizeof path, "%s-nojit", self_path);
    pid_t pid = fork();
    if (pid == 0) {
        execl(path, path, "child", "wx", (char *)NULL);
        _exit(99);
    }
    int status = -1;
    waitpid(pid, &status, 0);
    check(WIFEXITED(status) && WEXITSTATUS(status) == 0, "a program without the JIT mark is refused write+execute memory (status %#x)", status);
}

int child_wx(void) {
    int bad = 0;
    void *a = mmap(NULL, 4096, PROT_READ | PROT_WRITE | PROT_EXEC, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (a != MAP_FAILED || errno != EACCES) bad |= 1;
    void *b = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (mprotect(b, 4096, PROT_READ | PROT_WRITE | PROT_EXEC) == 0 || errno != EACCES) bad |= 2;
    int fd = memfd_create("wx", 0);
    ftruncate(fd, 4096);
    void *c = mmap(NULL, 4096, PROT_READ | PROT_EXEC, MAP_SHARED, fd, 0);
    if (c != MAP_FAILED) bad |= 4;
    if (bad) printf("BAD jit: the unmarked program got %#x\n", bad);
    return bad ? 1 : 0;
}

void test_jit(void) {
    unmarked();
    toggling();
    across_cores();
    dual_mapping();
    jsc_pool();
    zva();
}
