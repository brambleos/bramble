// The processor's flags across interrupts and page faults on the Wyse.
//
// A program may be interrupted between an instruction that sets a flag and the
// one that reads it, so every flag has to come back as it was. Two of them have
// done damage here:
//
// - PF, which a floating-point comparison uses for "one of them is not a
//   number". The kernel once set it on every return from an interrupt.
// - DF, which turns string instructions round. A C library sets it to copy
//   overlapping memory from the end. The kernel has string instructions of its
//   own and has to clear it when it is entered; when it did not, one page fault
//   in such a copy made the kernel clear the wrong page.
#define _GNU_SOURCE
#include <pthread.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <time.h>
#include <unistd.h>

#define CF 0x001u
#define PF 0x004u
#define AF 0x010u
#define ZF 0x040u
#define SF 0x080u
#define DF 0x400u
#define OF 0x800u
#define ALL (CF | PF | AF | ZF | SF | DF | OF)

static int failures;

static void check(int good, const char *what) {
    printf("%s %s\n", good ? "ok" : "FAIL", what);
    if (!good) failures++;
}

static double seconds(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec + t.tv_nsec / 1e9;
}

// Set the flags to `want`, count down for a while with instructions that leave
// every flag alone, and return them. The stack pointer skips the red zone first.
static uint64_t hold(uint64_t want, uint64_t turns) {
    uint64_t got;
    __asm__ volatile(
        "lea -128(%%rsp), %%rsp\n\t"
        "pushq %[want]\n\t"
        "popfq\n"
        "1: lea -1(%%rcx), %%rcx\n\t"
        "jrcxz 2f\n\t"
        "jmp 1b\n"
        "2: pushfq\n\t"
        "cld\n\t"
        "popq %[got]\n\t"
        "lea 128(%%rsp), %%rsp"
        : [got] "=r"(got), "+c"(turns)
        : [want] "r"(want | 0x202)
        : "cc", "memory");
    return got & ALL;
}

// The same for a comparison of two finite numbers: 1 when it came back as "not
// a number".
static int compare(double a, double b, uint64_t turns) {
    unsigned char odd;
    __asm__ volatile(
        "ucomisd %[b], %[a]\n"
        "1: lea -1(%%rcx), %%rcx\n\t"
        "jrcxz 2f\n\t"
        "jmp 1b\n"
        "2: setp %[odd]"
        : [odd] "=q"(odd), "+c"(turns)
        : [a] "x"(a), [b] "x"(b)
        : "cc");
    return odd;
}

static void backwards(char *to, const char *from, size_t n) {
    char *d = to + n - 1;
    const char *s = from + n - 1;
    __asm__ volatile("std\n\trep movsb\n\tcld" : "+D"(d), "+S"(s), "+c"(n) : : "cc", "memory");
}

static atomic_int stop, wrong, copies;

// Pages that are touched for the first time from the end, over and over, while
// the other threads keep the timer and the scheduler busy.
static void *copier(void *arg) {
    size_t n = 2 << 20;
    char *from = arg;
    while (!atomic_load(&stop)) {
        char *to = mmap(NULL, n, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        if (to == MAP_FAILED) { atomic_fetch_add(&wrong, 1); break; }
        backwards(to, from, n);
        if (memcmp(to, from, n) != 0) atomic_fetch_add(&wrong, 1);
        atomic_fetch_add(&copies, 1);
        munmap(to, n);
    }
    return NULL;
}

static atomic_int lost;

static void *flag_holder(void *arg) {
    static const uint64_t sets[] = { 0, CF, PF, AF, ZF, SF, DF, OF, ALL, ALL & ~PF, ALL & ~DF };
    uint64_t turns = *(uint64_t *)arg;
    for (int round = 0; round < 12; round++)
        for (size_t i = 0; i < sizeof sets / sizeof *sets; i++) {
            uint64_t got = hold(sets[i], turns);
            if (got != sets[i] && atomic_fetch_add(&lost, 1) < 5)
                printf("  flags %#llx came back as %#llx\n", (unsigned long long)sets[i], (unsigned long long)got);
        }
    return NULL;
}

int main(void) {
    setvbuf(stdout, NULL, _IOLBF, 0);
    // About 10 ms of counting, whatever the machine: several timer ticks.
    uint64_t turns = 100000;
    for (;;) {
        double t = seconds();
        hold(0, turns);
        if (seconds() - t > 0.010) break;
        turns *= 2;
    }

    int odd = 0;
    for (int i = 0; i < 50; i++) odd += compare(2.0, 1.0, turns) + compare(1.0, 2.0, turns) + compare(1.0, 1.0, turns);
    check(odd == 0, "a comparison of two numbers is never \"not a number\" after an interrupt");
    if (odd) printf("  %d of 150 were\n", odd);
    check(compare(0.0 / 0.0, 1.0, turns) == 1, "and one with a NaN still is");

    pthread_t t[6];
    for (int i = 0; i < 6; i++) pthread_create(&t[i], NULL, flag_holder, &turns);
    for (int i = 0; i < 6; i++) pthread_join(t[i], NULL);
    check(atomic_load(&lost) == 0, "six threads on four cores keep every flag");

    static char from[2 << 20];
    for (size_t i = 0; i < sizeof from; i++) from[i] = (char)(i * 31 + (i >> 12));
    for (int i = 0; i < 4; i++) pthread_create(&t[i], NULL, copier, from);
    for (int i = 0; i < 30; i++) usleep(100000);
    atomic_store(&stop, 1);
    for (int i = 0; i < 4; i++) pthread_join(t[i], NULL);
    printf("%d copies of 2 MiB from the end into new memory\n", atomic_load(&copies));
    check(atomic_load(&wrong) == 0 && atomic_load(&copies) > 0, "memory copied from the end through page faults is right");

    printf("flags: %s\n", failures ? "failed" : "all ok");
    return failures != 0;
}
