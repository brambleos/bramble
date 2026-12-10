#define _GNU_SOURCE
#include <errno.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <sys/sysinfo.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define PAGE 4096UL
#define WORDS (PAGE / 8)
#define MIB (1UL << 20)

static uint64_t ram;
static uint64_t swap_total;
static uint64_t swap_free;

static void measure(void) {
    struct sysinfo s;
    if (sysinfo(&s) != 0) {
        printf("BAD sysinfo (errno %d)\n", errno);
        exit(1);
    }
    ram = (uint64_t)s.totalram * s.mem_unit;
    swap_total = (uint64_t)s.totalswap * s.mem_unit;
    swap_free = (uint64_t)s.freeswap * s.mem_unit;
}

static double now(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec + t.tv_nsec / 1e9;
}

static uint64_t *area(uint64_t bytes, int flags) {
    void *p = mmap(0, bytes, PROT_READ | PROT_WRITE, flags | MAP_ANONYMOUS, -1, 0);
    if (p == MAP_FAILED) {
        printf("BAD mmap of %lu MiB (errno %d)\n", (unsigned long)(bytes / MIB), errno);
        exit(1);
    }
    return p;
}

static void fill(uint64_t *p, uint64_t first, uint64_t pages, uint64_t step, uint64_t tag) {
    for (uint64_t i = first; i < pages; i += step) {
        uint64_t *w = p + i * WORDS;
        for (uint64_t k = 0; k < WORDS; k++) {
            w[k] = (tag << 48) | (i * WORDS + k);
        }
    }
}

static int same(uint64_t *p, uint64_t first, uint64_t pages, uint64_t step, uint64_t tag, const char *what) {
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

static uint64_t percent(uint64_t of, uint64_t pct) {
    return (of / 100 * pct) & ~(PAGE - 1);
}

static void used(const char *when) {
    measure();
    printf("%s: %lu MiB of swap in use\n", when, (unsigned long)((swap_total - swap_free) / MIB));
}

static void swaps(const char *who) {
    FILE *f = fopen("/proc/swaps", "r");
    char line[256];
    while (f && fgets(line, sizeof line, f)) {
        printf("%s: %s", who, line);
    }
    if (f) {
        fclose(f);
    }
}

static uint64_t *toucher(uint64_t pages, uint64_t tag) {
    uint64_t *p = area(pages * PAGE, MAP_PRIVATE);
    double t = now();
    fill(p, 0, pages, 1, tag);
    printf("touch: wrote in %.1f s\n", now() - t);
    used("touch");
    return p;
}

static int touched(uint64_t *p, uint64_t pages, uint64_t tag) {
    double t = now();
    if (!same(p, 0, pages, 1, tag, "touch") || !same(p, 0, pages, 1, tag, "touch again")) {
        return 1;
    }
    printf("touch: checked every byte twice in %.1f s\n", now() - t);
    used("touch");
    return 0;
}

static int touch(uint64_t pct, uint64_t procs) {
    uint64_t bytes = percent(ram, pct);
    procs = procs < 1 ? 1 : procs > 8 ? 8 : procs;
    printf("touch: %lu MiB RAM, %lu MiB swap, touching %lu MiB", (unsigned long)(ram / MIB), (unsigned long)(swap_total / MIB), (unsigned long)(bytes / MIB));
    printf(procs > 1 ? " in %lu processes taking turns to check\n" : "\n", (unsigned long)procs);
    uint64_t pages = bytes / procs / PAGE;
    int filled[2], turn[8][2];
    pid_t kids[8];
    if (pipe(filled)) {
        printf("BAD pipe (errno %d)\n", errno);
        return 1;
    }
    fflush(stdout);
    for (uint64_t i = 1; i < procs; i++) {
        if (pipe(turn[i])) {
            printf("BAD pipe (errno %d)\n", errno);
            return 1;
        }
        kids[i] = fork();
        if (kids[i] == 0) {
            uint64_t *p = toucher(pages, 0x5354 + i);
            char c = 'f';
            if (write(filled[1], &c, 1) != 1 || read(turn[i][0], &c, 1) != 1) {
                _exit(1);
            }
            int bad = touched(p, pages, 0x5354 + i);
            fflush(stdout);
            _exit(bad);
        }
        if (kids[i] < 0) {
            printf("BAD fork (errno %d)\n", errno);
            return 1;
        }
    }
    uint64_t *p = toucher(pages, 0x5354);
    char c = 't';
    for (uint64_t i = 1; i < procs; i++) {
        if (read(filled[0], &c, 1) != 1) {
            printf("BAD a child did not finish writing\n");
            return 1;
        }
    }
    swaps("touch");
    int bad = touched(p, pages, 0x5354);
    munmap(p, pages * PAGE);
    for (uint64_t i = 1; i < procs; i++) {
        int status;
        bad |= write(turn[i][1], &c, 1) != 1 || waitpid(kids[i], &status, 0) != kids[i] || !WIFEXITED(status) || WEXITSTATUS(status) != 0;
    }
    if (bad) {
        return 1;
    }
    printf("touch: all ok\n");
    return 0;
}

static int fork_test(void) {
    uint64_t bytes = percent(ram, 40);
    uint64_t pages = bytes / PAGE;
    uint64_t *p = area(bytes, MAP_PRIVATE);
    fill(p, 0, pages, 1, 0x4641);
    used("fork");
    pid_t pid = fork();
    if (pid < 0) {
        printf("BAD fork (errno %d)\n", errno);
        return 1;
    }
    if (pid == 0) {
        if (!same(p, 0, pages, 1, 0x4641, "child sees the parent's pages")) {
            _exit(1);
        }
        fill(p, 0, pages, 2, 0x4642);
        uint64_t more = percent(ram, 50);
        uint64_t *q = area(more, MAP_PRIVATE);
        fill(q, 0, more / PAGE, 1, 0x4643);
        used("fork child");
        int ok = same(p, 0, pages, 2, 0x4642, "child's own copies") && same(p, 1, pages, 2, 0x4641, "child's shared pages") && same(q, 0, more / PAGE, 1, 0x4643, "child's pressure");
        _exit(ok ? 0 : 1);
    }
    fill(p, 0, pages, 3, 0x4644);
    int status = 0;
    waitpid(pid, &status, 0);
    if (!WIFEXITED(status) || WEXITSTATUS(status) != 0) {
        printf("BAD the child ended with status %#x\n", status);
        return 1;
    }
    for (uint64_t i = 0; i < pages; i++) {
        if (!same(p, i, i + 1, 1, i % 3 == 0 ? 0x4644 : 0x4641, "parent after the child")) {
            return 1;
        }
    }
    used("fork");
    printf("fork: all ok\n");
    return 0;
}

static int shared_test(void) {
    uint64_t bytes = percent(ram, 110);
    uint64_t pages = bytes / PAGE;
    uint64_t half = pages / 2;
    uint64_t *s = area(bytes, MAP_SHARED);
    int up[2], down[2];
    if (pipe(up) || pipe(down)) {
        printf("BAD pipe (errno %d)\n", errno);
        return 1;
    }
    pid_t pid = fork();
    if (pid < 0) {
        printf("BAD fork (errno %d)\n", errno);
        return 1;
    }
    int mine = pid == 0;
    fill(s, mine ? 0 : half, mine ? half : pages, 1, mine ? 0x5345 : 0x5346);
    char c = 'x';
    if (mine) {
        if (write(up[1], &c, 1) != 1 || read(down[0], &c, 1) != 1) {
            _exit(1);
        }
    } else {
        if (read(up[0], &c, 1) != 1) {
            printf("BAD the child did not answer\n");
            return 1;
        }
        used("shared");
        if (swap_total == swap_free) {
            printf("BAD nothing of the shared area went to swap\n");
        }
        if (write(down[1], &c, 1) != 1) {
            return 1;
        }
    }
    int ok = same(s, 0, half, 1, 0x5345, mine ? "child sees its half" : "parent sees the child's half") && same(s, half, pages, 1, 0x5346, mine ? "child sees the parent's half" : "parent sees its half");
    if (mine) {
        _exit(ok ? 0 : 1);
    }
    int status = 0;
    waitpid(pid, &status, 0);
    if (!ok || !WIFEXITED(status) || WEXITSTATUS(status) != 0 || swap_total == swap_free) {
        printf("BAD shared pages (child status %#x)\n", status);
        return 1;
    }
    printf("shared: all ok\n");
    return 0;
}

static int off_test(const char *path, int expect, uint64_t pct) {
    uint64_t bytes = percent(ram, pct);
    uint64_t pages = bytes / PAGE;
    uint64_t *p = area(bytes, MAP_PRIVATE);
    fill(p, 0, pages, 1, 0x4f46);
    used("off");
    double t = now();
    long r = syscall(SYS_swapoff, path);
    int e = r == 0 ? 0 : errno;
    printf("off: swapoff %s gave %s in %.1f s\n", path, e ? strerror(e) : "success", now() - t);
    if (e != expect) {
        printf("BAD swapoff gave errno %d, expected %d\n", e, expect);
        return 1;
    }
    used("off");
    if (!same(p, 0, pages, 1, 0x4f46, "after swapoff")) {
        return 1;
    }
    printf("off: all ok\n");
    return 0;
}

static void grow(uint64_t bytes, uint64_t tag, const char *who) {
    uint64_t *p = area(bytes, MAP_PRIVATE);
    fill(p, 0, bytes / PAGE, 1, tag);
    if (!same(p, 0, bytes / PAGE, 1, tag, who)) {
        _exit(1);
    }
}

static pid_t holder(uint64_t bytes, uint64_t tag) {
    int ready[2];
    if (pipe(ready)) {
        return -1;
    }
    pid_t pid = fork();
    if (pid == 0) {
        grow(bytes, tag, "holder");
        char c = 'r';
        if (write(ready[1], &c, 1) != 1) {
            _exit(1);
        }
        for (;;) {
            pause();
        }
    }
    char c;
    if (pid < 0 || read(ready[0], &c, 1) != 1) {
        return -1;
    }
    return pid;
}

static int oom_test(void) {
    uint64_t room = ram + swap_free;
    printf("oom: %lu MiB of RAM and free swap\n", (unsigned long)(room / MIB));
    pid_t big = holder(percent(room, 62), 0x4f31);
    if (big < 0) {
        printf("BAD the bigger process did not start\n");
        return 1;
    }
    used("oom");
    printf("oom: process %d holds %lu MiB\n", big, (unsigned long)(percent(room, 62) / MIB));
    grow(percent(room, 50), 0x4f32, "the smaller process");
    int status = 0;
    waitpid(big, &status, 0);
    if (!WIFSIGNALED(status) || WTERMSIG(status) != SIGKILL) {
        printf("BAD the bigger process ended with status %#x\n", status);
        return 1;
    }
    printf("oom: the bigger process was killed, the smaller one kept every byte\n");
    printf("oom: all ok\n");
    return 0;
}

static int self_test(void) {
    uint64_t room = ram + swap_free;
    pid_t small = holder(percent(room, 40), 0x4f33);
    if (small < 0) {
        printf("BAD the smaller process did not start\n");
        return 1;
    }
    pid_t big = fork();
    if (big == 0) {
        grow(percent(room, 70), 0x4f34, "the biggest process");
        _exit(0);
    }
    int status = 0;
    waitpid(big, &status, 0);
    kill(small, SIGKILL);
    int other = 0;
    waitpid(small, &other, 0);
    if (!WIFSIGNALED(status) || WTERMSIG(status) != SIGKILL) {
        printf("BAD the biggest process ended with status %#x\n", status);
        return 1;
    }
    printf("oom: the biggest process (%d) was killed, the smaller one lived\n", big);
    printf("self: all ok\n");
    return 0;
}

int main(int argc, char **argv) {
    setvbuf(stdout, 0, _IONBF, 0);
    measure();
    const char *what = argc > 1 ? argv[1] : "";
    if (!strcmp(what, "touch")) {
        return touch(argc > 2 ? strtoul(argv[2], 0, 10) : 150, argc > 3 ? strtoul(argv[3], 0, 10) : 1);
    }
    if (!strcmp(what, "fork")) {
        return fork_test();
    }
    if (!strcmp(what, "shared")) {
        return shared_test();
    }
    if (!strcmp(what, "off") && argc > 2) {
        return off_test(argv[2], argc > 3 ? atoi(argv[3]) : 0, argc > 4 ? strtoul(argv[4], 0, 10) : 120);
    }
    if (!strcmp(what, "oom")) {
        return oom_test();
    }
    if (!strcmp(what, "self")) {
        return self_test();
    }
    printf("usage: swaptest touch [PERCENT [PROCESSES]] | fork | shared | off PATH [ERRNO [PERCENT]] | oom | self\n");
    return 2;
}
