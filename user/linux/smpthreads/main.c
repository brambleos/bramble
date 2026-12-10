#define _GNU_SOURCE
#include <errno.h>
#include <pthread.h>
#include <sched.h>
#include <signal.h>
#include <stdarg.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/resource.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define MAXT 16
#define SAMPLE_MS 2

struct worker {
    pthread_t th;
    int index;
    long iters;
    int pin;
    int pin_err;
    int creator;
    int first;
    int last;
    int moves;
    int samples;
    int off_pin;
    unsigned long cores;
    unsigned long result;
};

static long per_ms;
static int failures;
static atomic_int started;
static atomic_int go;
static pthread_barrier_t frame_barrier;
static int frames;
static long band_iters;

static long now_us(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec * 1000000L + t.tv_nsec / 1000;
}

static long cpu_us(void) {
    struct rusage r;
    if (getrusage(RUSAGE_SELF, &r) != 0) return -1;
    return (r.ru_utime.tv_sec + r.ru_stime.tv_sec) * 1000000L + r.ru_utime.tv_usec + r.ru_stime.tv_usec;
}

static void bad(const char *fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    printf("BAD ");
    vprintf(fmt, ap);
    printf("\n");
    va_end(ap);
    fflush(stdout);
    failures++;
}

static unsigned long spin(long n, unsigned long x) {
    for (long i = 0; i < n; i++) {
        x = x * 6364136223846793005ul + 1442695040888963407ul;
        x ^= x >> 29;
        __asm__ volatile("" : "+r"(x));
    }
    return x;
}

static void calibrate(void) {
    long best = 0;
    for (int round = 0; round < 3; round++) {
        long n = 1 << 20, t0 = now_us();
        spin(n, t0);
        long took = now_us() - t0;
        if (took < 1) took = 1;
        long rate = n * 1000 / took;
        if (rate > best) best = rate;
    }
    per_ms = best > 0 ? best : 1;
}

static void *run(void *arg) {
    struct worker *w = arg;
    if (w->pin >= 0) {
        cpu_set_t set;
        CPU_ZERO(&set);
        CPU_SET(w->pin, &set);
        w->pin_err = sched_setaffinity(0, sizeof set, &set) == 0 ? 0 : errno;
    }
    atomic_fetch_add(&started, 1);
    while (!atomic_load(&go)) sched_yield();
    unsigned long x = 0x9e3779b97f4a7c15ul + w->index;
    long step = per_ms * SAMPLE_MS, left = w->iters;
    int last = -1;
    while (left > 0) {
        int core = sched_getcpu();
        if (w->samples > 0 && core != last) w->moves++;
        last = w->last = core;
        if (w->samples == 0) w->first = core;
        if (w->pin >= 0 && core != w->pin) w->off_pin++;
        if (core >= 0) w->cores |= 1ul << (core & 63);
        w->samples++;
        long n = left < step ? left : step;
        x = spin(n, x);
        left -= n;
    }
    w->result = x;
    return NULL;
}

static void *band(void *arg) {
    struct worker *w = arg;
    unsigned long x = 0x9e3779b97f4a7c15ul + w->index;
    int last = -1;
    for (int f = 0; f < frames; f++) {
        if ((f & 7) == 0) {
            int core = sched_getcpu();
            if (w->samples > 0 && core != last) w->moves++;
            last = core;
            if (w->samples == 0) w->first = core;
            if (core >= 0) w->cores |= 1ul << (core & 63);
            w->samples++;
        }
        x = spin(band_iters, x);
        pthread_barrier_wait(&frame_barrier);
    }
    w->result = x;
    return NULL;
}

struct timing {
    long wall;
    long cpu;
    unsigned long cores;
};

static struct timing team(int n, long total, const int *pins, struct worker *ws) {
    memset(ws, 0, sizeof(struct worker) * n);
    atomic_store(&started, 0);
    atomic_store(&go, 0);
    int here = sched_getcpu();
    for (int i = 0; i < n; i++) {
        ws[i].index = i;
        ws[i].iters = total / n;
        ws[i].pin = pins ? pins[i] : -1;
        ws[i].creator = here;
        if (pthread_create(&ws[i].th, NULL, run, &ws[i]) != 0) {
            bad("pthread_create %d failed", i);
            return (struct timing){0};
        }
    }
    while (atomic_load(&started) < n) sched_yield();
    long c0 = cpu_us(), t0 = now_us();
    atomic_store(&go, 1);
    for (int i = 0; i < n; i++) pthread_join(ws[i].th, NULL);
    long t1 = now_us();
    usleep(30000);
    long c1 = cpu_us();
    struct timing t = {t1 - t0, c1 - c0, 0};
    for (int i = 0; i < n; i++) t.cores |= ws[i].cores;
    return t;
}

static struct timing bands(int n, int count, long per_band, struct worker *ws) {
    memset(ws, 0, sizeof(struct worker) * n);
    frames = count;
    band_iters = per_band;
    pthread_barrier_init(&frame_barrier, NULL, n);
    long c0 = cpu_us(), t0 = now_us();
    for (int i = 0; i < n; i++) {
        ws[i].index = i;
        ws[i].pin = -1;
        pthread_create(&ws[i].th, NULL, band, &ws[i]);
    }
    for (int i = 0; i < n; i++) pthread_join(ws[i].th, NULL);
    long t1 = now_us();
    usleep(30000);
    long c1 = cpu_us();
    pthread_barrier_destroy(&frame_barrier);
    struct timing t = {t1 - t0, c1 - c0, 0};
    for (int i = 0; i < n; i++) t.cores |= ws[i].cores;
    return t;
}

static void show_workers(const char *what, int n, struct worker *ws) {
    for (int i = 0; i < n; i++)
        printf("smpthreads: %s thread %d: made on core %d, first ran on %d, cores %#lx, %d moves in %d samples\n", what, i, ws[i].creator, ws[i].first, ws[i].cores, ws[i].moves, ws[i].samples);
}

static int online(void) {
    FILE *f = fopen("/sys/devices/system/cpu/online", "r");
    int lo = 0, hi = -1;
    if (f) {
        if (fscanf(f, "%d-%d", &lo, &hi) < 2) hi = lo;
        fclose(f);
    }
    if (hi >= lo && lo == 0) return hi + 1;
    long n = sysconf(_SC_NPROCESSORS_ONLN);
    return n > 0 ? (int)n : 1;
}

static int bench(int n, long ms, double want) {
    struct worker ws[MAXT];
    calibrate();
    long total = per_ms * ms;
    printf("smpthreads: %d cores online, %ld iterations per ms, %ld ms of work\n", online(), per_ms, ms);
    struct timing one = team(1, total, NULL, ws);
    printf("smpthreads: 1 thread: wall %ld ms, cpu %ld ms\n", one.wall / 1000, one.cpu / 1000);
    show_workers("solo", 1, ws);
    struct timing many = team(n, total, NULL, ws);
    double speedup = many.wall > 0 ? (double)one.wall / many.wall : 0;
    double busy = many.wall > 0 ? (double)many.cpu / many.wall : 0;
    printf("smpthreads: %d threads: wall %ld ms, cpu %ld ms, %.2f cores busy, speedup %.2f\n", n, many.wall / 1000, many.cpu / 1000, busy, speedup);
    show_workers("team", n, ws);
    printf("smpthreads: cores used %#lx\n", many.cores);
    if (want > 0 && speedup < want) bad("%d threads were only %.2fx faster than one, want %.2fx", n, speedup, want);
    if (__builtin_popcountl(many.cores) < 2) bad("sched_getcpu saw only cores %#lx", many.cores);
    return 0;
}

static void frames_bench(int n, int count, long band_us, double want) {
    struct worker ws[MAXT];
    calibrate();
    long per_band = per_ms * band_us / 1000;
    struct timing one = bands(1, count, per_band * n, ws);
    struct timing many = bands(n, count, per_band, ws);
    double speedup = many.wall > 0 ? (double)one.wall / many.wall : 0;
    printf("smpthreads: %d frames of %d bands of %ld us: 1 thread %ld ms, %d threads %ld ms (cpu %ld ms), speedup %.2f\n", count, n, band_us, one.wall / 1000, n, many.wall / 1000, many.cpu / 1000, speedup);
    show_workers("band", n, ws);
    if (want > 0 && speedup < want) bad("banded frames were only %.2fx faster on %d threads, want %.2fx", speedup, n, want);
}

static void pin_test(void) {
    struct worker ws[MAXT];
    int cores = online();
    cpu_set_t set;
    CPU_ZERO(&set);
    if (sched_getaffinity(0, sizeof set, &set) != 0) bad("sched_getaffinity failed: %s", strerror(errno));
    int count = CPU_COUNT(&set);
    printf("smpthreads: affinity has %d of %d cores\n", count, cores);
    if (count != cores) bad("sched_getaffinity has %d cores, %d online", count, cores);
    for (int c = 0; c < cores; c++)
        if (!CPU_ISSET(c, &set)) bad("core %d missing from sched_getaffinity", c);
    calibrate();
    int pins[MAXT];
    for (int c = 0; c < cores && c < MAXT; c++) pins[c] = c;
    struct timing t = team(cores, per_ms * 300 * cores, pins, ws);
    for (int c = 0; c < cores; c++) {
        printf("smpthreads: pinned to %d: cores %#lx, %d of %d samples elsewhere\n", c, ws[c].cores, ws[c].off_pin, ws[c].samples);
        if (ws[c].pin_err) bad("pinning to core %d failed: %s", c, strerror(ws[c].pin_err));
        if (ws[c].off_pin || ws[c].cores != 1ul << c) bad("a thread pinned to core %d ran on %#lx", c, ws[c].cores);
    }
    printf("smpthreads: %d pinned threads: wall %ld ms, cpu %ld ms\n", cores, t.wall / 1000, t.cpu / 1000);
    int last = cores - 1;
    int both[2] = {last, last};
    struct timing shared = team(2, per_ms * 400, both, ws);
    struct timing apart = team(2, per_ms * 400, NULL, ws);
    printf("smpthreads: two threads pinned to core %d: wall %ld ms; unpinned: wall %ld ms\n", last, shared.wall / 1000, apart.wall / 1000);
    if (shared.cores != 1ul << last) bad("two threads pinned to core %d ran on %#lx", last, shared.cores);
    if (shared.wall < apart.wall * 3 / 2) bad("two threads pinned to one core took %ld ms, two free threads %ld ms", shared.wall / 1000, apart.wall / 1000);
    CPU_ZERO(&set);
    CPU_SET(1, &set);
    if (sched_setaffinity(0, sizeof set, &set) != 0) bad("pinning the main thread failed: %s", strerror(errno));
    for (int i = 0; i < 20; i++) {
        spin(per_ms, i);
        if (sched_getcpu() != 1) {
            bad("main thread pinned to 1 ran on %d", sched_getcpu());
            break;
        }
    }
    cpu_set_t got;
    CPU_ZERO(&got);
    sched_getaffinity(0, sizeof got, &got);
    if (CPU_COUNT(&got) != 1 || !CPU_ISSET(1, &got)) bad("sched_getaffinity after pinning has %d cores", CPU_COUNT(&got));
    CPU_ZERO(&set);
    CPU_SET(cores + 5 < 63 ? cores + 5 : 63, &set);
    errno = 0;
    if (sched_setaffinity(0, sizeof set, &set) == 0 || errno != EINVAL) bad("pinning to a core that is not there gave %s", strerror(errno));
    pid_t tid = (pid_t)syscall(SYS_gettid);
    CPU_ZERO(&set);
    for (int c = 0; c < cores; c++) CPU_SET(c, &set);
    if (sched_setaffinity(tid, sizeof set, &set) != 0) bad("unpinning by thread id failed: %s", strerror(errno));
    if (sched_setaffinity(999999, sizeof set, &set) == 0 || errno != ESRCH) bad("pinning a missing thread gave %s", strerror(errno));
    pthread_t other;
    struct worker w = {.index = 9, .iters = per_ms * 200, .pin = -1};
    atomic_store(&go, 1);
    pthread_create(&other, NULL, run, &w);
    CPU_ZERO(&set);
    CPU_SET(0, &set);
    int e = pthread_setaffinity_np(other, sizeof set, &set);
    pthread_join(other, NULL);
    if (e != 0) bad("pthread_setaffinity_np failed: %s", strerror(e));
    printf("smpthreads: pinned from outside to 0: cores %#lx, last on %d\n", w.cores, w.last);
    if (e == 0 && w.last != 0) bad("a thread pinned to core 0 by pthread_setaffinity_np ended on core %d", w.last);
}

static void crowd(int others, int n, long ms) {
    pid_t kids[MAXT];
    for (int k = 0; k < others && k < MAXT; k++) {
        kids[k] = fork();
        if (kids[k] == 0) {
            unsigned long x = k;
            for (;;) x = spin(1 << 20, x);
        }
    }
    usleep(100000);
    struct worker ws[MAXT];
    calibrate();
    long total = per_ms * ms;
    struct timing many = team(n, total, NULL, ws);
    double busy = many.wall > 0 ? (double)many.cpu / many.wall : 0;
    printf("smpthreads: %d threads beside %d busy processes: wall %ld ms for %ld ms of work, cpu %ld ms, %.2f cores busy\n", n, others, many.wall / 1000, ms, many.cpu / 1000, busy);
    show_workers("crowd", n, ws);
    for (int k = 0; k < others && k < MAXT; k++) kill(kids[k], SIGKILL);
    for (int k = 0; k < others && k < MAXT; k++) waitpid(kids[k], NULL, 0);
    double fair = (double)n * online() / (n + others);
    if (busy < fair * 0.6) bad("beside %d busy processes the threads got %.2f cores, a fair share is %.2f", others, busy, fair);
}

int main(int argc, char **argv) {
    setvbuf(stdout, NULL, _IOLBF, 0);
    const char *mode = argc > 1 ? argv[1] : "bench";
    if (strcmp(mode, "bench") == 0) {
        bench(argc > 2 ? atoi(argv[2]) : 4, argc > 3 ? atol(argv[3]) : 1500, argc > 4 ? atof(argv[4]) : 0);
    } else if (strcmp(mode, "bands") == 0) {
        frames_bench(argc > 2 ? atoi(argv[2]) : 4, argc > 3 ? atoi(argv[3]) : 200, argc > 4 ? atol(argv[4]) : 2000, argc > 5 ? atof(argv[5]) : 0);
    } else if (strcmp(mode, "pin") == 0) {
        pin_test();
    } else if (strcmp(mode, "crowd") == 0) {
        crowd(argc > 2 ? atoi(argv[2]) : 2, argc > 3 ? atoi(argv[3]) : 4, argc > 4 ? atol(argv[4]) : 1500);
    } else if (strcmp(mode, "spin") == 0) {
        unsigned long x = 1;
        for (;;) x = spin(1 << 20, x);
    } else {
        fprintf(stderr, "usage: smpthreads bench|bands|pin|crowd|spin\n");
        return 2;
    }
    printf("smpthreads %s: %s\n", mode, failures ? "failed" : "all ok");
    return failures != 0;
}
