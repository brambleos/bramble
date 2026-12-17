// slicebench: two loads for measuring how a finished slice is handed on.
//
//   ping [threads] [rounds] [spin_us]   pairs (threads / 2) that take turns, each
//                                        computing spin_us and then waking the partner
//                                        and waiting on its own futex (default 8 2000 200);
//   spin [threads] [ms]                 threads that only compute for ms of wall time
//                                        (default 8 1500).
//
// Both print the slice, wait and lag counters of /proc/bramble/speed before and after,
// plus the lines the kernel's report carries for the handoff (temporary, job
// tt-slice-handoff), so a run can be read without a second tool.
#define _GNU_SOURCE
#include <errno.h>
#include <linux/futex.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/resource.h>
#include <sys/syscall.h>
#include <time.h>
#include <unistd.h>

#define MAXT 16

static long now_us(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec * 1000000L + t.tv_nsec / 1000;
}

static unsigned long spin(long n, unsigned long x) {
    for (long i = 0; i < n; i++) {
        x = x * 6364136223846793005ul + 1442695040888963407ul;
        x ^= x >> 29;
        __asm__ volatile("" : "+r"(x));
    }
    return x;
}

static long per_us; // spin iterations in one microsecond

static void calibrate(void) {
    long best = 0;
    for (int r = 0; r < 3; r++) {
        long n = 1 << 20, t0 = now_us();
        spin(n, t0);
        long took = now_us() - t0;
        if (took < 1) took = 1;
        long rate = n / took;
        if (rate > best) best = rate;
    }
    per_us = best > 0 ? best : 1;
}

static int futex(int *at, int op, int val) {
    return (int)syscall(SYS_futex, at, op, val, NULL, NULL, 0);
}

// The lines of /proc/bramble/speed this job reads. Printed whole, before and after.
static const char *KEEP[] = {
    "seconds ", "slices ", "wait_hist", "lag_hist", "cores ", "core0_loop_ms",
    "smpdist ", "smpwake ", "core0_idle ", "calls ", "calls_on_cores ",
    "reclaims ", "replays ", NULL,
};

static void dump(const char *tag) {
    FILE *f = fopen("/proc/bramble/speed", "r");
    if (!f) {
        printf("slicebench: no /proc/bramble/speed: %s\n", strerror(errno));
        return;
    }
    char line[4096];
    while (fgets(line, sizeof line, f)) {
        for (const char **k = KEEP; *k; k++) {
            if (strncmp(line, *k, strlen(*k)) == 0) {
                printf("%s %s", tag, line);
                break;
            }
        }
    }
    fclose(f);
}

struct pair {
    int w[2]; // one futex word per thread, cache-line padded
} __attribute__((aligned(64)));

struct pinger {
    struct pair *p;
    int me;
    long rounds;
    unsigned long x;
};

static void *ping(void *arg) {
    struct pinger *g = arg;
    struct pair *p = g->p;
    int me = g->me, other = 1 - g->me;
    unsigned long x = 0x9e3779b97f4a7c15ul + me;
    for (long r = 1; r <= g->rounds; r++) {
        x = spin(per_us * 200, x);
        atomic_store_explicit((_Atomic int *)&p->w[other], (int)r, memory_order_release);
        futex(&p->w[other], FUTEX_WAKE_PRIVATE, 1);
        while (atomic_load_explicit((_Atomic int *)&p->w[me], memory_order_acquire) < r) futex(&p->w[me], FUTEX_WAIT_PRIVATE, r - 1);
    }
    g->x = x;
    return NULL;
}

struct spinner {
    int index;
    unsigned long x;
    unsigned long chunks;
};

static atomic_int stop;

static void *spinner(void *arg) {
    struct spinner *s = arg;
    unsigned long x = 0x9e3779b97f4a7c15ul + s->index;
    unsigned long n = 0;
    while (!atomic_load_explicit(&stop, memory_order_relaxed)) {
        x = spin(per_us * 50, x);
        n++;
    }
    s->x = x;
    s->chunks = n;
    return NULL;
}

static int run_ping(int n, long rounds, long us) {
    struct pinger g[MAXT];
    pthread_t th[MAXT];
    static struct pair pairs[MAXT / 2] __attribute__((aligned(64)));
    if (n < 2 || n > MAXT || (n & 1)) {
        printf("slicebench: ping needs an even thread count up to %d\n", MAXT);
        return 2;
    }
    for (int i = 0; i < n / 2; i++) pairs[i].w[0] = pairs[i].w[1] = 0;
    for (int i = 0; i < n; i++) {
        g[i] = (struct pinger){&pairs[i / 2], i & 1, rounds, 0};
        if (pthread_create(&th[i], NULL, ping, &g[i]) != 0) {
            printf("slicebench: pthread_create %d failed\n", i);
            return 1;
        }
    }
    for (int i = 0; i < n; i++) pthread_join(th[i], NULL);
    (void)us;
    return 0;
}

static int run_spin(int n, long ms) {
    struct spinner s[MAXT];
    pthread_t th[MAXT];
    if (n < 1 || n > MAXT) {
        printf("slicebench: spin needs 1 to %d threads\n", MAXT);
        return 2;
    }
    atomic_store(&stop, 0);
    for (int i = 0; i < n; i++) {
        s[i] = (struct spinner){i, 0};
        if (pthread_create(&th[i], NULL, spinner, &s[i]) != 0) {
            printf("slicebench: pthread_create %d failed\n", i);
            return 1;
        }
    }
    usleep((useconds_t)ms * 1000);
    atomic_store(&stop, 1);
    unsigned long chunks = 0;
    for (int i = 0; i < n; i++) {
        pthread_join(th[i], NULL);
        chunks += s[i].chunks;
    }
    printf("slicebench: spin work %lu chunks of 50 us (%lu ms of compute)\n", chunks, chunks / 20);
    return 0;
}

int main(int argc, char **argv) {
    setvbuf(stdout, NULL, _IOLBF, 0);
    const char *mode = argc > 1 ? argv[1] : "";
    calibrate();
    dump("before");
    long t0 = now_us();
    int rc;
    if (strcmp(mode, "ping") == 0) {
        int n = argc > 2 ? atoi(argv[2]) : 8;
        long rounds = argc > 3 ? atol(argv[3]) : 2000;
        long us = argc > 4 ? atol(argv[4]) : 200;
        rc = run_ping(n, rounds, us);
        printf("slicebench: ping %d threads, %ld rounds, %ld us compute: %.1f ms\n", n, rounds, us, (now_us() - t0) / 1000.0);
    } else if (strcmp(mode, "spin") == 0) {
        int n = argc > 2 ? atoi(argv[2]) : 8;
        long ms = argc > 3 ? atol(argv[3]) : 1500;
        rc = run_spin(n, ms);
        printf("slicebench: spin %d threads, %ld ms: %.1f ms\n", n, ms, (now_us() - t0) / 1000.0);
    } else {
        printf("usage: slicebench ping [threads] [rounds] [spin_us] | spin [threads] [ms]\n");
        return 2;
    }
    dump("after");
    return rc;
}
