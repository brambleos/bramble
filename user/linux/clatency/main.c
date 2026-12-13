#define _GNU_SOURCE
#include <stdio.h>
#include <stdlib.h>
#include <sys/syscall.h>
#include <time.h>
#include <unistd.h>

#define SLOTS 200001

static unsigned counts[SLOTS];

static double now_us(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec * 1e6 + t.tv_nsec / 1e3;
}

static long at(long n, long q) {
    long want = n * q / 1000, seen = 0;
    for (long i = 0; i < SLOTS; i++) {
        seen += counts[i];
        if (seen > want)
            return i;
    }
    return SLOTS - 1;
}

int main(int argc, char **argv) {
    double seconds = argc > 1 ? atof(argv[1]) : 5;
    const char *label = argc > 2 ? argv[2] : "run";
    long n = 0, slow = 0, worst = 0;
    double start = now_us(), last = start, end = start + seconds * 1e6, stalled = 0;
    for (;;) {
        syscall(SYS_getppid);
        double t = now_us();
        double gap = t - last;
        last = t;
        long us = (long)gap;
        counts[us < SLOTS ? us : SLOTS - 1]++;
        n++;
        if (us > worst)
            worst = us;
        if (gap > 2000) {
            slow++;
            stalled += gap;
        }
        if (t >= end)
            break;
    }
    printf("clatency: %s: %ld calls in %.1f s, median %ld us, 99th %ld us, 99.9th %ld us, worst %ld us, %ld over 2 ms (%.0f ms in all)\n", label, n, (last - start) / 1e6,
           at(n, 500), at(n, 990), at(n, 999), worst, slow, stalled / 1e3);
    return 0;
}
