#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define PAGE 4096UL
#define WORDS (PAGE / 8)
#define MIB (1UL << 20)
#define STACK_FILL (6UL << 20)
#if defined(__aarch64__)
#define ADD_IMM(n) (0x11000000u | ((uint32_t)(n) << 10))
#define RET 0xd65f03c0u
#define CODE_LEN 8
#else
// x86_64: add edi, imm32; mov eax, edi; ret
#define CODE_LEN 9
#endif

typedef int (*fn)(int);

static double now(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec + t.tv_nsec / 1e9;
}

static long meminfo(const char *key) {
    FILE *f = fopen("/proc/meminfo", "r");
    char line[128];
    long v = -1;
    size_t n = strlen(key);
    while (f && fgets(line, sizeof line, f)) {
        if (strncmp(line, key, n) == 0 && line[n] == ':') {
            v = atol(line + n + 1);
            break;
        }
    }
    if (f) {
        fclose(f);
    }
    return v;
}

static long swap_used_mib(void) {
    return (meminfo("SwapTotal") - meminfo("SwapFree")) / 1024;
}

static void fill(uint64_t *p, uint64_t pages, uint64_t step, uint64_t tag) {
    for (uint64_t i = 0; i < pages; i += step) {
        uint64_t *w = p + i * WORDS;
        for (uint64_t k = 0; k < WORDS; k++) {
            w[k] = (tag << 48) | (i * WORDS + k);
        }
    }
}

static int check(uint64_t *p, uint64_t first, uint64_t pages, uint64_t step, uint64_t tag, const char *what) {
    for (uint64_t i = first; i < pages; i += step) {
        uint64_t *w = p + i * WORDS;
        for (uint64_t k = 0; k < WORDS; k++) {
            uint64_t want = (tag << 48) | (i * WORDS + k);
            if (w[k] != want) {
                printf("BAD %s: page %lu word %lu is %016lx, not %016lx\n", what, (unsigned long)i, (unsigned long)k, (unsigned long)w[k], (unsigned long)want);
                return 0;
            }
        }
    }
    return 1;
}

static int check_back(uint64_t *p, uint64_t pages, uint64_t tag, const char *what) {
    for (uint64_t i = pages; i-- > 0;) {
        if (!check(p, i, i + 1, 1, tag, what)) {
            return 0;
        }
    }
    return 1;
}

static uint64_t *anon(uint64_t bytes, int flags) {
    void *p = mmap(0, bytes, PROT_READ | PROT_WRITE, flags | MAP_ANONYMOUS, -1, 0);
    if (p == MAP_FAILED) {
        printf("BAD mmap of %lu MiB (errno %d)\n", (unsigned long)(bytes / MIB), errno);
        exit(1);
    }
    return p;
}

static uint64_t *heap(uint64_t bytes) {
    uintptr_t cur = syscall(SYS_brk, 0);
    uintptr_t want = (cur + PAGE - 1) & ~(PAGE - 1);
    if ((uintptr_t)syscall(SYS_brk, want + bytes) != want + bytes) {
        printf("BAD brk of %lu MiB\n", (unsigned long)(bytes / MIB));
        exit(1);
    }
    return (uint64_t *)want;
}

static int stack_round(uint64_t tag, int (*middle)(void *), void *arg) {
    uint64_t pages = STACK_FILL / PAGE;
    uint64_t *s = __builtin_alloca(STACK_FILL);
    fill(s, pages, 1, tag);
    __asm__ volatile("" ::"r"(s) : "memory");
    int bad = middle(arg);
    return bad | !check(s, 0, pages, 1, tag, "main stack");
}

struct job {
    uint64_t mib;
    uint64_t tag;
    uint64_t *heap;
    double write_s;
    double read_s;
    long swap_peak;
};

static int touch_body(void *arg) {
    struct job *j = arg;
    uint64_t brk_bytes = (j->mib / 8) * MIB;
    uint64_t map_bytes = j->mib * MIB - brk_bytes;
    uint64_t *h = j->heap;
    uint64_t *m = anon(map_bytes, MAP_PRIVATE);
    double t = now();
    fill(h, brk_bytes / PAGE, 1, j->tag);
    fill(m, map_bytes / PAGE, 1, j->tag + 1);
    j->write_s = now() - t;
    j->swap_peak = swap_used_mib();
    printf("touch: wrote %lu MiB (%lu MiB brk heap, %lu MiB mmap, 6 MiB main stack) in %.1f s; %ld MiB of swap in use\n", (unsigned long)j->mib, (unsigned long)(brk_bytes / MIB), (unsigned long)(map_bytes / MIB), j->write_s, j->swap_peak);
    fflush(stdout);
    t = now();
    int ok = check_back(m, map_bytes / PAGE, j->tag + 1, "mmap") && check_back(h, brk_bytes / PAGE, j->tag, "brk heap");
    j->read_s = now() - t;
    long s = swap_used_mib();
    if (s > j->swap_peak) {
        j->swap_peak = s;
    }
    return !ok;
}

static int touch(uint64_t mib, uint64_t tag) {
    struct job j = { .mib = mib, .tag = tag, .heap = heap((mib / 8) * MIB) };
    double t = now();
    int bad = stack_round(tag + 2, touch_body, &j);
    if (bad) {
        return 1;
    }
    printf("touch: read every page back, newest first, in %.1f s, %.1f s in all; %ld MiB of swap in use at the peak\n", j.read_s, now() - t, j.swap_peak);
    printf("touch %lu: all ok\n", (unsigned long)tag);
    return 0;
}

static int fork_test(uint64_t mib) {
    uint64_t pages = mib * MIB / PAGE;
    uint64_t *p = anon(mib * MIB, MAP_PRIVATE);
    double t = now();
    fill(p, pages, 1, 0x4641);
    printf("fork: wrote %lu MiB in %.1f s; %ld MiB of swap in use\n", (unsigned long)mib, now() - t, swap_used_mib());
    fflush(stdout);
    pid_t pid = fork();
    if (pid < 0) {
        printf("BAD fork (errno %d)\n", errno);
        return 1;
    }
    if (pid == 0) {
        int ok = check(p, 0, pages, 1, 0x4641, "child sees the parent's pages");
        fill(p, pages, 2, 0x4642);
        ok = ok && check(p, 0, pages, 2, 0x4642, "child's own copies") && check(p, 1, pages, 2, 0x4641, "child's shared pages");
        printf("fork: child checked %lu MiB, rewrote half; %ld MiB of swap in use\n", (unsigned long)mib, swap_used_mib());
        fflush(stdout);
        _exit(ok ? 0 : 1);
    }
    fill(p, pages, 3, 0x4644);
    int status = 0;
    waitpid(pid, &status, 0);
    if (!WIFEXITED(status) || WEXITSTATUS(status) != 0) {
        printf("BAD the child ended with status %#x\n", status);
        return 1;
    }
    for (uint64_t i = 0; i < pages; i++) {
        if (!check(p, i, i + 1, 1, i % 3 == 0 ? 0x4644 : 0x4641, "parent after the child")) {
            return 1;
        }
    }
    printf("fork: parent's pages intact after the child; %.1f s in all\n", now() - t);
    printf("fork: all ok\n");
    return 0;
}

#if defined(__aarch64__)
static void sync_code(void *exec_at, void *write_at, size_t len) {
    unsigned long ctr;
    __asm__ volatile("mrs %0, ctr_el0" : "=r"(ctr));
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
// x86_64 caches are coherent with the store stream, so an mfence that
// completes the store before the instruction fetch is all the sync the
// newly emitted code needs.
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

static int run_all(uint8_t *rx, uint8_t *own, uint64_t pages, int round, const char *what) {
    for (uint64_t i = 0; i < pages; i++) {
        int want = 1000 + (int)((i * 7 + round) % 4000);
        if (((fn)(rx + i * PAGE))(1000) != want || ((fn)(own + i * PAGE))(1000) != want) {
            printf("BAD %s: code page %lu returned the wrong value in round %d\n", what, (unsigned long)i, round);
            return 0;
        }
    }
    return 1;
}

static int jit(uint64_t code_mib, uint64_t press_mib) {
    uint64_t pages = code_mib * MIB / PAGE;
    int fd = memfd_create("jit", MFD_CLOEXEC);
    if (fd < 0 || ftruncate(fd, (off_t)(pages * PAGE)) != 0) {
        printf("BAD memfd (errno %d)\n", errno);
        return 1;
    }
    uint8_t *rw = mmap(0, pages * PAGE, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    uint8_t *rx = mmap(0, pages * PAGE, PROT_READ | PROT_EXEC, MAP_SHARED, fd, 0);
    uint8_t *own = mmap(0, pages * PAGE, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (rw == MAP_FAILED || rx == MAP_FAILED || own == MAP_FAILED) {
        printf("BAD mmap of the code pools (errno %d)\n", errno);
        return 1;
    }
    double t = now();
    for (int round = 0; round < 3; round++) {
        if (round > 0 && mprotect(own, pages * PAGE, PROT_READ | PROT_WRITE) != 0) {
            printf("BAD mprotect RW (errno %d)\n", errno);
            return 1;
        }
        for (uint64_t i = 0; i < pages; i++) {
            int imm = (int)((i * 7 + round) % 4000);
            emit(rw + i * PAGE, imm);
            emit(own + i * PAGE, imm);
            sync_code(rx + i * PAGE, rw + i * PAGE, CODE_LEN);
        }
        if (mprotect(own, pages * PAGE, PROT_READ | PROT_EXEC) != 0) {
            printf("BAD mprotect RX (errno %d)\n", errno);
            return 1;
        }
        __builtin___clear_cache((char *)own, (char *)own + pages * PAGE);
        if (!run_all(rx, own, pages, round, "before pressure")) {
            return 1;
        }
        uint64_t *m = anon(press_mib * MIB, MAP_PRIVATE);
        fill(m, press_mib * MIB / PAGE, 1, 0x4a49);
        long swapped = swap_used_mib();
        int ok = check_back(m, press_mib * MIB / PAGE, 0x4a49, "jit pressure") && run_all(rx, own, pages, round, "after pressure");
        munmap(m, press_mib * MIB);
        if (!ok) {
            return 1;
        }
        printf("jit: round %d: %lu code pages in a memfd mapped RW and RX and %lu in mprotected anonymous memory ran right after %lu MiB of pressure (%ld MiB of swap in use)\n", round, (unsigned long)pages,
               (unsigned long)pages, (unsigned long)press_mib, swapped);
        fflush(stdout);
    }
    printf("jit: %.1f s in all\n", now() - t);
    printf("jit: all ok\n");
    return 0;
}

static int hog(uint64_t mib) {
    uint64_t pages = mib * MIB / PAGE;
    uint64_t *p = anon(mib * MIB, MAP_PRIVATE | MAP_NORESERVE);
    printf("hog: touching %lu MiB\n", (unsigned long)mib);
    fflush(stdout);
    for (uint64_t i = 0; i < pages; i++) {
        p[i * WORDS] = i;
        if ((i & 0x3fff) == 0 && i) {
            printf("hog: %lu MiB touched, %ld MiB of swap in use\n", (unsigned long)(i * PAGE / MIB), swap_used_mib());
            fflush(stdout);
        }
    }
    printf("BAD hog: touched all %lu MiB and was not stopped\n", (unsigned long)mib);
    return 1;
}

// Memory pressure while a second process writes the card and flushes it: the file
// system's own traffic on the disk the swap area lives on, in the middle of the
// swap writes. The writer checks every file it writes, back from the card.
static int card_writer(void) {
    static char buf[1 << 20];
    for (unsigned long round = 1;; round++) {
        int fd = open("/root/mix.bin", O_CREAT | O_TRUNC | O_WRONLY, 0644);
        if (fd < 0) {
            printf("BAD mix: open for writing (errno %d)\n", errno);
            return 3;
        }
        for (int k = 0; k < 6; k++) {
            memset(buf, (int)(round + (unsigned long)k), sizeof buf);
            for (size_t done = 0; done < sizeof buf;) {
                ssize_t n = write(fd, buf + done, sizeof buf - done);
                if (n <= 0) {
                    printf("BAD mix: write (errno %d)\n", errno);
                    return 3;
                }
                done += (size_t)n;
            }
        }
        if (fsync(fd) != 0) {
            printf("BAD mix: fsync (errno %d)\n", errno);
            return 3;
        }
        close(fd);
        sync();
        fd = open("/root/mix.bin", O_RDONLY);
        for (int k = 0; fd >= 0 && k < 6; k++) {
            size_t got = 0;
            while (got < sizeof buf) {
                ssize_t n = read(fd, buf + got, sizeof buf - got);
                if (n <= 0) {
                    break;
                }
                got += (size_t)n;
            }
            if (got != sizeof buf || buf[0] != (char)(round + (unsigned long)k) || buf[sizeof buf - 1] != (char)(round + (unsigned long)k)) {
                printf("BAD mix: round %lu read back wrong\n", round);
                return 3;
            }
        }
        if (fd < 0) {
            printf("BAD mix: open for reading (errno %d)\n", errno);
            return 3;
        }
        close(fd);
        if (round % 25 == 0) {
            printf("mix: card writer round %lu ok\n", round);
        }
    }
}

static int mix(uint64_t mib) {
    pid_t kid = fork();
    if (kid < 0) {
        printf("BAD fork (errno %d)\n", errno);
        return 1;
    }
    if (kid == 0) {
        _exit(card_writer());
    }
    int rc = touch(mib, 0x4d58);
    int status = 0;
    pid_t done = waitpid(kid, &status, WNOHANG);
    if (done == kid) {
        printf("BAD mix: the card writer ended by itself, status %#x\n", status);
        return 1;
    }
    kill(kid, SIGKILL);
    waitpid(kid, &status, 0);
    if (rc == 0) {
        printf("mix: all ok\n");
    }
    return rc;
}

int main(int argc, char **argv) {
    setvbuf(stdout, NULL, _IOLBF, 0);
    if (argc >= 3 && strcmp(argv[1], "touch") == 0) {
        return touch(strtoull(argv[2], 0, 10), argc > 3 ? strtoull(argv[3], 0, 10) : 0x5354);
    }
    if (argc >= 3 && strcmp(argv[1], "mix") == 0) {
        return mix(strtoull(argv[2], 0, 10));
    }
    if (argc >= 3 && strcmp(argv[1], "fork") == 0) {
        return fork_test(strtoull(argv[2], 0, 10));
    }
    if (argc >= 4 && strcmp(argv[1], "jit") == 0) {
        return jit(strtoull(argv[2], 0, 10), strtoull(argv[3], 0, 10));
    }
    if (argc >= 3 && strcmp(argv[1], "hog") == 0) {
        return hog(strtoull(argv[2], 0, 10));
    }
    printf("usage: swappress touch MIB [TAG] | fork MIB | mix MIB | jit CODE_MIB PRESSURE_MIB | hog MIB\n");
    return 2;
}
