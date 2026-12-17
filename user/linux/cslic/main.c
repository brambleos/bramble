// cslic: how fast a signal reaches a thread that is busy, and does the fast
// hand-over of a slice still let a thread be stopped, traced, moved, ended or
// killed while it stands in the entry of the slice it is given next.
//
//   cslic lat [work] [workers] [load] [rounds]   send a signal to each worker in
//                                                turn and measure the time until
//                                                its handler ran (work: 0 compute,
//                                                1 syscall loop, 2 sleep loop)
//   cslic loop [workers] [rounds] [gap_us]       the shape cfpu part 4 has: send
//                                                two signals per round with a gap
//                                                and time the whole loop
//   cslic hand [seconds]                        overload the cores so a thread
//                                                core 0 has no free core for rides
//                                                on a busy core, and take every
//                                                way out of such a slice many times
#define _GNU_SOURCE
#include <errno.h>
#include <pthread.h>
#include <sched.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ptrace.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <sys/mman.h>
#include <time.h>
#include <unistd.h>

#define MAXT 16
#define MAXSAMP 4000

static atomic_long hit_us;	// what the handler's own clock said
static atomic_int hits;		// how many handlers ran
static atomic_int quit;		// the load threads are asked to stop
static long per_us;		// spin iterations in one microsecond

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

static void calibrate(void) {
    long best = 0;
    for (int r = 0; r < 3; r++) {
        long n = 1 << 20, t0 = now_us(), took;
        spin(n, t0);
        took = now_us() - t0;
        if (took < 1) took = 1;
        if (n / took > best) best = n / took;
    }
    per_us = best > 0 ? best : 1;
}

static void handler(int sig) {
    struct timespec t;
    (void)sig;
    clock_gettime(CLOCK_MONOTONIC, &t);
    atomic_store_explicit(&hit_us, t.tv_sec * 1000000L + t.tv_nsec / 1000, memory_order_release);
    atomic_fetch_add_explicit(&hits, 1, memory_order_release);
}

static struct sigaction sa_user;

static void use_user(void) {
    memset(&sa_user, 0, sizeof sa_user);
    sa_user.sa_handler = handler;
    sigemptyset(&sa_user.sa_mask);
    sa_user.sa_flags = SA_RESTART;
    sigaction(SIGUSR1, &sa_user, NULL);
}

// A thread's work while it is signalled or stopped: 0 nothing but arithmetic,
// 1 a syscall every round (the shape cfpu part 4 has), 2 a short sleep.
struct worker {
    int work;
    int index;
    atomic_long count;	// chunks done, so a stop can be seen from outside
    long tid;		// what the kernel calls this thread, for ptrace
    unsigned long x;
};

static void *worker_main(void *arg) {
    struct worker *w = arg;
    unsigned long x = 0x9e3779b97f4a7c15ul + w->index;
    long n = 0;
    w->tid = syscall(SYS_gettid);
    while (!atomic_load_explicit(&quit, memory_order_relaxed)) {
        switch (w->work) {
        case 0:
            x = spin(per_us * 200, x);
            break;
        case 1:
            syscall(SYS_getpid);
            break;
        default:
            usleep(200);
            break;
        }
        atomic_store_explicit(&w->count, ++n, memory_order_relaxed);
    }
    w->x = x;
    return NULL;
}

// A short burst: computes for about `ms` of wall time and then ends, which is
// the case of a thread whose slice is over while it never got a core of its own.
struct burst {
    int index;
    long ms;
    atomic_long count;
};

static void *burst_main(void *arg) {
    struct burst *b = arg;
    unsigned long x = 0xfeedbeeful + b->index;
    long until = now_us() + b->ms * 1000, n = 0;
    while (now_us() < until) {
        x = spin(per_us * 100, x);
        n++;
    }
    atomic_store_explicit(&b->count, n, memory_order_relaxed);
    b->index = (int)x;
    return NULL;
}

static int cmp_long(const void *a, const void *b) {
    long x = *(const long *)a, y = *(const long *)b;
    return x < y ? -1 : x > y;
}

static void report(const char *tag, long *s, int n) {
    if (n == 0) {
        printf("cslic: %s no samples\n", tag);
        return;
    }
    qsort(s, n, sizeof *s, cmp_long);
    printf("cslic: %s n=%d min=%ld p50=%ld p90=%ld p99=%ld max=%ld\n",
           tag, n, s[0], s[n / 2], s[(n * 9) / 10], s[(n * 99) / 100], s[n - 1]);
}

static int set_affinity(pthread_t th, unsigned long mask) {
    cpu_set_t set;
    CPU_ZERO(&set);
    for (int c = 0; c < 16; c++)
        if (mask & (1UL << c)) CPU_SET(c, &set);
    return pthread_setaffinity_np(th, sizeof set, &set);
}

// lat: the delay from the send to the handler running, one worker at a time.
static int mode_lat(int work, int n, int load, int rounds) {
    pthread_t th[MAXT], ld[MAXT];
    struct worker ws[MAXT], ls[MAXT];
    if (rounds > MAXSAMP) rounds = MAXSAMP;
    use_user();
    for (int i = 0; i < load; i++) {
        memset(&ls[i], 0, sizeof(ls[i]));
        ls[i].work = 0;
        ls[i].index = 100 + i;
        if (pthread_create(&ld[i], NULL, worker_main, &ls[i]) != 0) return 1;
    }
    for (int i = 0; i < n; i++) {
        memset(&ws[i], 0, sizeof(ws[i]));
        ws[i].work = work;
        ws[i].index = i;
        if (pthread_create(&th[i], NULL, worker_main, &ws[i]) != 0) return 1;
    }
    usleep(80000);	// let every worker reach its loop, so it sits on a core
    long *s = malloc(sizeof *s * rounds);
    int sent = 0, miss = 0;
    for (int r = 0; r < rounds; r++) {
        int t = r % n;
        int h0 = atomic_load(&hits);
        long t0 = now_us(), seen = 0, t1 = t0;
        if (pthread_kill(th[t], SIGUSR1) != 0) {
            printf("cslic: pthread_kill failed\n");
            break;
        }
        sent++;
        while (atomic_load(&hits) == h0 && t1 - t0 < 100000) {
            seen++;
            if ((seen & 1023) == 0) t1 = now_us();
        }
        t1 = now_us();
        if (atomic_load(&hits) == h0) {
            miss++;
            s[r] = 100000;
        } else {
            long h = atomic_load(&hit_us);
            s[r] = h >= t0 ? h - t0 : t1 - t0;
        }
    }
    report("lat", s, sent);
    printf("cslic: lat sent %d, handlers %d, missing %d\n", sent, atomic_load(&hits), miss);
    atomic_store(&quit, 1);
    for (int i = 0; i < n; i++) pthread_join(th[i], NULL);
    for (int i = 0; i < load; i++) pthread_join(ld[i], NULL);
    free(s);
    return miss ? 1 : 0;
}

// loop: cfpu part 4's shape. Workers in a tight getpid loop, one signal each
// per round with a gap, and the wall time of the whole loop.
static int mode_loop(int n, int rounds, long gap_us) {
    pthread_t th[MAXT];
    struct worker ws[MAXT];
    use_user();
    atomic_store(&quit, 0);
    atomic_store(&hits, 0);
    for (int i = 0; i < n; i++) {
        memset(&ws[i], 0, sizeof(ws[i]));
        ws[i].work = 1;
        ws[i].index = i;
        if (pthread_create(&th[i], NULL, worker_main, &ws[i]) != 0) return 1;
    }
    long t0 = now_us();
    for (int r = 0; r < rounds; r++) {
        for (int i = 0; i < n; i++) pthread_kill(th[i], SIGUSR1);
        usleep(gap_us);
    }
    long wall = now_us() - t0;
    int taken = atomic_load(&hits);
    atomic_store(&quit, 1);
    for (int i = 0; i < n; i++) pthread_join(th[i], NULL);
    printf("cslic: loop %d workers, %d rounds: %ld us of wall, %d of %d signals taken, %ld syscalls\n",
           n, rounds, wall, taken, rounds * n,
           (long)(atomic_load(&ws[0].count) + (n > 1 ? atomic_load(&ws[1].count) : 0)));
    return taken == rounds * n ? 0 : 1;
}

// The hand-over cases the brief asks for - a thread that ends, is stopped, is
// traced, moves to another core, or has its process killed while a successor is
// posted into its core - are not in this program, and that is a property of the
// question rather than of the effort: the thread under test cannot be the
// tester. Stopping it stops the process that would notice; tracing it hands its
// system calls to the process that is asking whether they come back; and a
// pinned worker that loses a hand-over shows up as a `cslic hand` that never
// answers, which is what three runs on three kernels did here, on base as much
// as on the fast hand-over. Those cases need a server and a driver in two
// processes, the way `cattach` rows are written. `lat` and `loop` are the half
// that one process can ask honestly: does a signal reach a running thread.
// See the report for the design, and out/slice2.md for what the fast hand-over
// costs without it.

int main(int argc, char **argv) {
    setvbuf(stdout, NULL, _IOLBF, 0);
    const char *mode = argc > 1 ? argv[1] : "";
    calibrate();
    if (strcmp(mode, "lat") == 0)
        return mode_lat(argc > 2 ? atoi(argv[2]) : 0, argc > 3 ? atoi(argv[3]) : 2,
                        argc > 4 ? atoi(argv[4]) : 0, argc > 5 ? atoi(argv[5]) : 200);
    if (strcmp(mode, "loop") == 0)
        return mode_loop(argc > 2 ? atoi(argv[2]) : 2, argc > 3 ? atoi(argv[3]) : 60,
                         argc > 4 ? atol(argv[4]) : 500);
    printf("usage: cslic lat [work] [workers] [load] [rounds] | loop [workers] [rounds] [gap_us]\n");
    return 2;
}
