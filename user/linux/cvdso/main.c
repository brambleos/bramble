/* plan 3.3: measure what a clock read costs through the vDSO and through the
 * system call, in one process, under the same conditions.
 *
 * The two paths are the two ways a program can ask for the time: musl calls the
 * image the kernel mapped for it, and the kernel's own entry point for anything
 * the image does not answer. Both must give the same time; only the cost should
 * differ. Everything is printed in a form the test script can read, with no
 * units implied by prose.
 *
 * Built by `make test-vdso` with zig cc for the board's musl triple, packed as
 * cvdso.app, and run at the shell prompt by the boot test.
 */
#define _GNU_SOURCE
#include <stdio.h>
#include <sys/wait.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <errno.h>
#include <unistd.h>
#include <sys/auxv.h>
#include <sys/syscall.h>
#include <sys/time.h>

/* Reads per measurement. Small enough to finish inside a boot test, large
 * enough that the timer reading around it is worth less than a percent. */
#define CALLS 200000u

/* Past the end of the clock table: nothing answers this id, and the fast path must
 * not invent an answer for it either. */
#define CLOCK_ID_NOT_SUPPORTED 999

/* The two coarse clocks and boottime are answered from the page too, so they
 * are measured; PROCESS_CPUTIME_ID is not, and is here to show that a clock the
 * fast path declines is answered by the system call rather than failing. */
static const struct {
    const char *name;
    clockid_t clock;
    int vdso;
} CLOCKS[] = {
    {"monotonic", CLOCK_MONOTONIC, 1},
    {"realtime", CLOCK_REALTIME, 1},
    {"mono_coarse", CLOCK_MONOTONIC_COARSE, 1},
    {"real_coarse", CLOCK_REALTIME_COARSE, 1},
    {"boottime", CLOCK_BOOTTIME, 1},
{"proc_cpu", CLOCK_PROCESS_CPUTIME_ID, 0},
};


/* One timing loop through the C library, which is the path that uses the vDSO
 * when the image is there. */
static double lib_loop(clockid_t clock, struct timespec *last, unsigned n) {
    struct timespec t;
    struct timespec begin;
    clock_gettime(CLOCK_MONOTONIC, &begin);
    for (unsigned i = 0; i < n; i++)
        clock_gettime(clock, &t);
    struct timespec end;
    clock_gettime(CLOCK_MONOTONIC, &end);
    *last = t;
    return (end.tv_sec - begin.tv_sec) * 1e9 + (end.tv_nsec - begin.tv_nsec);
}

/* The same loop through the trap, called directly so the comparison is not
 * "my path versus someone else's guess at it". */
static double trap_loop(clockid_t clock, struct timespec *last, unsigned n) {
    struct timespec t;
    struct timespec begin;
    syscall(SYS_clock_gettime, CLOCK_MONOTONIC, &begin);
    for (unsigned i = 0; i < n; i++)
        syscall(SYS_clock_gettime, clock, &t);
    struct timespec end;
    syscall(SYS_clock_gettime, CLOCK_MONOTONIC, &end);
    *last = t;
    return (end.tv_sec - begin.tv_sec) * 1e9 + (end.tv_nsec - begin.tv_nsec);
}

static double diff_ns(const struct timespec *a, const struct timespec *b) {
    double s = (double)(a->tv_sec - b->tv_sec) * 1e9;
    return s + (double)(a->tv_nsec - b->tv_nsec);
}

/* The two paths read the same counter, so they must agree to within the
 * nanoseconds the counter can move between two calls. Sampled back to back - a
 * difference taken between the end of one loop and the end of the next is just
 * the time the first loop took, which is not a claim about either path. */
static double worst_agreement(clockid_t clock, unsigned n) {
    double worst = 0;
    for (unsigned i = 0; i < n; i += 64) {
        struct timespec a, b;
        clock_gettime(clock, &a);
        syscall(SYS_clock_gettime, clock, &b);
        double d = diff_ns(&a, &b);
        if (d < 0)
            d = -d;
        if (d > worst)
            worst = d;
    }
    return worst;
}

int main(int argc, char **argv) {
    unsigned n = argc > 1 ? (unsigned)strtoul(argv[1], 0, 10) : CALLS;
    if (n < 1000 || n > 100000000u)
        n = CALLS;
    printf("cvdso: calls %u auxv_sysinfo_ehdr %lu\n", n, getauxval(AT_SYSINFO_EHDR));
    for (unsigned i = 0; i < sizeof(CLOCKS) / sizeof(CLOCKS[0]); i++) {
        struct timespec unused;
        double worst = worst_agreement(CLOCKS[i].clock, 1024);
        double lib = lib_loop(CLOCKS[i].clock, &unused, n);
        double trap = trap_loop(CLOCKS[i].clock, &unused, n);
        printf("cvdso: %s vdso %.1f syscall %.1f speedup %.1f drift %.0f\n", CLOCKS[i].name, lib / n, trap / n,
               CLOCKS[i].vdso && lib > 0 ? trap / lib : 0.0, worst);
    }
    struct timeval tv;
    struct timespec b, e;
    clock_gettime(CLOCK_MONOTONIC, &b);
    for (unsigned i = 0; i < n; i++)
        gettimeofday(&tv, 0);
    clock_gettime(CLOCK_MONOTONIC, &e);
    printf("cvdso: gettimeofday vdso %.1f\n", ((e.tv_sec - b.tv_sec) * 1e9 + (e.tv_nsec - b.tv_nsec)) / n);
    /* The child never runs the dynamic loader, so if the fast path were set up
     * by relocations at load time this is where it would break: the pages are
     * mapped per address space at exec and fork just shares them. */
    pid_t kid = fork();
    if (kid == 0) {
        struct timespec k;
        _exit(clock_gettime(CLOCK_MONOTONIC, &k) == 0 && k.tv_sec >= 0 ? 0 : 1);
    }
    int status = 0;
    waitpid(kid, &status, 0);
    /* The raw status, not a word: 0 means the child exited cleanly, and anything
     * else says whether it died of a signal (a fault in the page) or exited 1
     * (the fast path declined in a child). */
    printf("cvdso: fork rc %d status %d\n", (WIFEXITED(status) && WEXITSTATUS(status) == 0) ? 0 : 1, status);
    /* A clock the page does not carry has to reach the system call and come back
     * the way the system call says it should - EINVAL, not a timestamp. If the
     * image answered this clock from the monotonic values, the fast path would
     * be lying about a clock the kernel does not have, and this line is how you
     * would find out. */
    struct timespec ignored;
    errno = 0;
    int rc = clock_gettime(CLOCK_ID_NOT_SUPPORTED, &ignored);
    printf("cvdso: fallthrough rc %d errno %d\n", rc, rc ? errno : 0);
    return 0;
}
