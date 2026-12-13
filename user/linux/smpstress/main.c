#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/futex.h>
#include <poll.h>
#include <pthread.h>
#include <sched.h>
#include <setjmp.h>
#include <signal.h>
#include <stdarg.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/eventfd.h>
#include <sys/inotify.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <time.h>
#include <unistd.h>
#include <netinet/in.h>
#include <arpa/inet.h>

#define COUNTERS 6
#define QUEUE 16
#define PRODUCERS 3
#define CONSUMERS 3
#define PIPES 2
#define EVENTERS 3
#define FANS 3
#define TOUCHERS 2
#define TOUCH_PAGES 64
#define FILERS 3
#define RECORDS 1024
#define STATTERS 3
#define PATH_DIR "/tmp/smpstress.d"

static atomic_int failures;
static atomic_int stop;
static long deadline_us;

static void bad(const char *fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    printf("BAD ");
    vprintf(fmt, ap);
    printf("\n");
    va_end(ap);
    fflush(stdout);
    atomic_fetch_add(&failures, 1);
}

static long now_us(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec * 1000000L + t.tv_nsec / 1000;
}

static int done(void) {
    return atomic_load(&stop) || now_us() >= deadline_us;
}

static long futex(atomic_int *at, int op, int val, const struct timespec *ts, int bits) {
    return syscall(SYS_futex, at, op, val, ts, NULL, bits);
}

static pthread_mutex_t count_lock = PTHREAD_MUTEX_INITIALIZER;
static long counter;
static long counted[COUNTERS];

static void *count_worker(void *arg) {
    long i = (long)arg;
    while (!done()) {
        for (int k = 0; k < 64; k++) {
            pthread_mutex_lock(&count_lock);
            counter++;
            counted[i]++;
            pthread_mutex_unlock(&count_lock);
        }
    }
    return NULL;
}

static pthread_mutex_t q_lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t q_full = PTHREAD_COND_INITIALIZER;
static pthread_cond_t q_empty = PTHREAD_COND_INITIALIZER;
static long q_items[QUEUE];
static int q_head, q_len, q_closed;
static long produced_sum[PRODUCERS], consumed_sum[CONSUMERS], consumed_n[CONSUMERS];
static long produced_n[PRODUCERS];

static void *producer(void *arg) {
    long i = (long)arg;
    long v = 1;
    while (!done()) {
        pthread_mutex_lock(&q_lock);
        while (q_len == QUEUE && !q_closed) pthread_cond_wait(&q_empty, &q_lock);
        if (q_closed) {
            pthread_mutex_unlock(&q_lock);
            break;
        }
        q_items[(q_head + q_len) % QUEUE] = v * PRODUCERS + i;
        q_len++;
        produced_sum[i] += v * PRODUCERS + i;
        produced_n[i]++;
        pthread_cond_signal(&q_full);
        pthread_mutex_unlock(&q_lock);
        v++;
    }
    return NULL;
}

static void *consumer(void *arg) {
    long i = (long)arg;
    for (;;) {
        pthread_mutex_lock(&q_lock);
        while (q_len == 0 && !q_closed) pthread_cond_wait(&q_full, &q_lock);
        if (q_len == 0) {
            pthread_mutex_unlock(&q_lock);
            break;
        }
        long item = q_items[q_head];
        q_head = (q_head + 1) % QUEUE;
        q_len--;
        consumed_sum[i] += item;
        consumed_n[i]++;
        pthread_cond_signal(&q_empty);
        pthread_mutex_unlock(&q_lock);
    }
    return NULL;
}

static atomic_int turn;
static long pings[2];
static long ping_seq;

static void *pinger(void *arg) {
    long me = (long)arg;
    for (;;) {
        int t;
        while ((t = atomic_load(&turn)) != me && t != 2) futex(&turn, FUTEX_WAIT | FUTEX_PRIVATE_FLAG, t, NULL, 0);
        if (t == 2) break;
        if ((ping_seq & 1) != me) bad("ping-pong: thread %ld ran out of turn at %ld", me, ping_seq);
        ping_seq++;
        pings[me]++;
        atomic_store(&turn, done() ? 2 : 1 - (int)me);
        futex(&turn, FUTEX_WAKE | FUTEX_PRIVATE_FLAG, 1, NULL, 0);
    }
    futex(&turn, FUTEX_WAKE | FUTEX_PRIVATE_FLAG, 8, NULL, 0);
    return NULL;
}

static atomic_int never;
static long timed_waits;

static void *timed_worker(void *arg) {
    (void)arg;
    int round = 0;
    while (!done()) {
        long ms = 1 + round % 3;
        struct timespec rel = {0, ms * 1000000L};
        long t0 = now_us();
        long r = futex(&never, FUTEX_WAIT | FUTEX_PRIVATE_FLAG, 0, &rel, 0);
        long took = now_us() - t0;
        if (r != -1 || errno != ETIMEDOUT) bad("relative futex wait returned %ld errno %d", r, errno);
        if (took < ms * 1000) bad("relative futex wait of %ld ms woke after %ld us", ms, took);
        struct timespec abs;
        clock_gettime(CLOCK_MONOTONIC, &abs);
        abs.tv_nsec += ms * 1000000L;
        if (abs.tv_nsec >= 1000000000L) {
            abs.tv_sec++;
            abs.tv_nsec -= 1000000000L;
        }
        r = futex(&never, FUTEX_WAIT_BITSET | FUTEX_PRIVATE_FLAG, 0, &abs, FUTEX_BITSET_MATCH_ANY);
        long end = abs.tv_sec * 1000000L + abs.tv_nsec / 1000;
        long early = end - now_us();
        if (r != -1 || errno != ETIMEDOUT) bad("absolute futex wait returned %ld errno %d", r, errno);
        if (early > 0) bad("absolute futex wait of %ld ms woke %ld us before its time", ms, early);
        struct timespec nap = {0, ms * 1000000L};
        t0 = now_us();
        if (nanosleep(&nap, NULL) != 0) bad("nanosleep failed errno %d", errno);
        took = now_us() - t0;
        if (took < ms * 1000) bad("nanosleep of %ld ms woke after %ld us", ms, took);
        timed_waits += 3;
        round++;
    }
    return NULL;
}

static atomic_int bitword;
static atomic_int bit_ready;
static atomic_long bit_woke;

static void *bit_waiter(void *arg) {
    (void)arg;
    atomic_store(&bit_ready, 1);
    long r = futex(&bitword, FUTEX_WAIT_BITSET | FUTEX_PRIVATE_FLAG, 0, NULL, 0x1);
    if (r != 0 && errno != EAGAIN) bad("bitset waiter returned %ld errno %d", r, errno);
    atomic_store(&bit_woke, now_us());
    return NULL;
}

static long bit_check(void) {
    pthread_t th;
    atomic_store(&bitword, 0);
    atomic_store(&bit_ready, 0);
    atomic_store(&bit_woke, 0);
    pthread_create(&th, NULL, bit_waiter, NULL);
    while (!atomic_load(&bit_ready)) sched_yield();
    usleep(20000);
    long woke = futex(&bitword, FUTEX_WAKE_BITSET | FUTEX_PRIVATE_FLAG, 1, NULL, 0x2);
    if (woke != 0) bad("a wake with bits 0x2 woke %ld waiters with bits 0x1", woke);
    usleep(20000);
    if (atomic_load(&bit_woke)) bad("the bitset waiter woke without a matching wake");
    long t0 = now_us();
    long n = 0;
    while (!atomic_load(&bit_woke) && now_us() - t0 < 2000000) {
        n += futex(&bitword, FUTEX_WAKE_BITSET | FUTEX_PRIVATE_FLAG, 1, NULL, 0x3);
        usleep(1000);
    }
    pthread_join(th, NULL);
    if (n != 1) bad("matching bitset wakes woke %ld waiters, not 1", n);
    return atomic_load(&bit_woke) - t0;
}

static atomic_int sig_word;
static atomic_int sig_ready;
static atomic_int sig_seen;
static long sig_result, sig_errno;

static void on_usr1(int s) {
    (void)s;
    atomic_store(&sig_seen, 1);
}

static void *sig_waiter(void *arg) {
    (void)arg;
    atomic_store(&sig_ready, 1);
    sig_result = futex(&sig_word, FUTEX_WAIT | FUTEX_PRIVATE_FLAG, 0, NULL, 0);
    sig_errno = errno;
    return NULL;
}

static long signal_check(void) {
    struct sigaction sa;
    memset(&sa, 0, sizeof sa);
    sa.sa_handler = on_usr1;
    sigaction(SIGUSR1, &sa, NULL);
    pthread_t th;
    atomic_store(&sig_ready, 0);
    pthread_create(&th, NULL, sig_waiter, NULL);
    while (!atomic_load(&sig_ready)) sched_yield();
    usleep(20000);
    long t0 = now_us();
    pthread_kill(th, SIGUSR1);
    pthread_join(th, NULL);
    long took = now_us() - t0;
    if (!atomic_load(&sig_seen)) bad("SIGUSR1 handler did not run in the futex waiter");
    if (sig_result != -1 || sig_errno != EINTR) bad("a signal ended a futex wait with %ld errno %ld, not EINTR", sig_result, sig_errno);
    return took;
}

struct piper {
    int out[2];
    int back[2];
    long rounds;
};

static struct piper pipers[PIPES];

static void *pipe_echo(void *arg) {
    struct piper *p = arg;
    uint64_t want = 0, v;
    for (;;) {
        ssize_t n = read(p->out[0], &v, sizeof v);
        if (n == 0) break;
        if (n != sizeof v) {
            bad("pipe echo read %zd errno %d", n, errno);
            break;
        }
        if (v != want) bad("pipe echo got %llu, expected %llu", (unsigned long long)v, (unsigned long long)want);
        want = v + 1;
        if (write(p->back[1], &v, sizeof v) != sizeof v) bad("pipe echo write errno %d", errno);
    }
    close(p->back[1]);
    return NULL;
}

static void *pipe_driver(void *arg) {
    struct piper *p = arg;
    uint64_t v = 0, got;
    while (!done()) {
        if (write(p->out[1], &v, sizeof v) != sizeof v) {
            bad("pipe write errno %d", errno);
            break;
        }
        if (read(p->back[0], &got, sizeof got) != sizeof got || got != v) {
            bad("pipe round %llu came back as %llu", (unsigned long long)v, (unsigned long long)got);
            break;
        }
        v++;
    }
    p->rounds = (long)v;
    close(p->out[1]);
    return NULL;
}

static int fan[2];
static long fan_n[FANS], fan_sum[FANS];
static long fan_written;

static void *fan_writer(void *arg) {
    (void)arg;
    uint64_t v = 0;
    while (!done()) {
        v++;
        if (write(fan[1], &v, sizeof v) != sizeof v) {
            bad("fan write errno %d", errno);
            v--;
            break;
        }
    }
    fan_written = (long)v;
    close(fan[1]);
    return NULL;
}

static void *fan_reader(void *arg) {
    long i = (long)arg;
    struct pollfd p = {.fd = fan[0], .events = POLLIN};
    for (;;) {
        int r = poll(&p, 1, (fan_n[i] & 7) ? 100 : 0);
        if (r < 0 && errno == EINTR) continue;
        if (r < 0) {
            bad("fan poll errno %d", errno);
            break;
        }
        if (r == 0) continue;
        if (!(p.revents & (POLLIN | POLLHUP))) bad("fan poll revents %#x", p.revents);
        uint64_t v;
        ssize_t n = read(fan[0], &v, sizeof v);
        if (n == 0) break;
        if (n < 0 && errno == EAGAIN) continue;
        if (n != sizeof v) {
            bad("fan read %zd errno %d", n, errno);
            break;
        }
        fan_n[i]++;
        fan_sum[i] += (long)v;
    }
    return NULL;
}

static int sp[2], sp_pass;
static long sp_sent, sp_got, sp_rights;

static void *sock_sender(void *arg) {
    (void)arg;
    uint64_t v = 0;
    while (!done()) {
        v++;
        ssize_t n;
        if (v % 16 == 0) {
            char ctl[CMSG_SPACE(sizeof(int))] = {0};
            struct iovec io = {.iov_base = &v, .iov_len = sizeof v};
            struct msghdr m = {.msg_iov = &io, .msg_iovlen = 1, .msg_control = ctl, .msg_controllen = sizeof ctl};
            struct cmsghdr *c = CMSG_FIRSTHDR(&m);
            c->cmsg_level = SOL_SOCKET;
            c->cmsg_type = SCM_RIGHTS;
            c->cmsg_len = CMSG_LEN(sizeof(int));
            memcpy(CMSG_DATA(c), &sp_pass, sizeof(int));
            n = sendmsg(sp[0], &m, 0);
        } else {
            n = write(sp[0], &v, sizeof v);
        }
        if (n != sizeof v) {
            bad("socket send %zd errno %d", n, errno);
            v--;
            break;
        }
    }
    sp_sent = (long)v;
    shutdown(sp[0], SHUT_WR);
    return NULL;
}

static void *sock_receiver(void *arg) {
    (void)arg;
    uint64_t want = 1;
    for (long k = 0;; k++) {
        uint64_t v;
        ssize_t n;
        int fd = -1;
        if (k % 5 == 0) {
            struct pollfd p = {.fd = sp[1], .events = POLLIN};
            if (poll(&p, 1, 1000) < 0) bad("socket poll errno %d", errno);
        }
        if (k % 3 == 0) {
            char ctl[CMSG_SPACE(sizeof(int) * 4)];
            struct iovec io = {.iov_base = &v, .iov_len = sizeof v};
            struct msghdr m = {.msg_iov = &io, .msg_iovlen = 1, .msg_control = ctl, .msg_controllen = sizeof ctl};
            n = recvmsg(sp[1], &m, 0);
            for (struct cmsghdr *c = n > 0 ? CMSG_FIRSTHDR(&m) : NULL; c; c = CMSG_NXTHDR(&m, c)) {
                if (c->cmsg_level == SOL_SOCKET && c->cmsg_type == SCM_RIGHTS) {
                    if (fd >= 0 || c->cmsg_len != CMSG_LEN(sizeof(int))) bad("socket record %llu came with more than one fd", (unsigned long long)v);
                    memcpy(&fd, CMSG_DATA(c), sizeof(int));
                }
            }
        } else {
            n = read(sp[1], &v, sizeof v);
        }
        if (n == 0) break;
        if (n != sizeof v) {
            bad("socket receive %zd errno %d", n, errno);
            break;
        }
        if (v != want) bad("socket got record %llu, expected %llu", (unsigned long long)v, (unsigned long long)want);
        want = v + 1;
        if (k % 3 == 0 && (v % 16 == 0) != (fd >= 0)) bad("socket record %llu came with fd %d", (unsigned long long)v, fd);
        if (fd >= 0) {
            struct stat st;
            if (fstat(fd, &st) || !S_ISFIFO(st.st_mode)) bad("a passed fd is not the pipe");
            close(fd);
            sp_rights++;
        }
        sp_got++;
    }
    return NULL;
}

static int efd;
static long event_sent[EVENTERS];
static long event_got;

static void *event_writer(void *arg) {
    long i = (long)arg;
    while (!done()) {
        uint64_t one = 1;
        if (write(efd, &one, sizeof one) != sizeof one) {
            bad("eventfd write errno %d", errno);
            break;
        }
        event_sent[i]++;
        if ((event_sent[i] & 63) == 0) sched_yield();
    }
    return NULL;
}

static void *event_reader(void *arg) {
    (void)arg;
    for (;;) {
        uint64_t v;
        ssize_t n = read(efd, &v, sizeof v);
        if (n != sizeof v) {
            bad("eventfd read %zd errno %d", n, errno);
            break;
        }
        if (v >= (uint64_t)1 << 40) {
            event_got += (long)(v - ((uint64_t)1 << 40));
            break;
        }
        event_got += (long)v;
    }
    return NULL;
}

#define EP_END 0xff

static int ep_pipe[2], ep_efd, ep_fd;
static long ep_sent_n, ep_sent_sum, ep_sent_events, ep_got_n, ep_got_sum, ep_got_events, ep_waits;

static void *ep_writer(void *arg) {
    (void)arg;
    while (!done()) {
        unsigned char b = (unsigned char)(ep_sent_n % 200 + 1);
        if (write(ep_pipe[1], &b, 1) != 1) {
            bad("epoll pipe write errno %d", errno);
            break;
        }
        ep_sent_n++;
        ep_sent_sum += b;
        uint64_t one = 1;
        if (write(ep_efd, &one, sizeof one) != sizeof one) {
            bad("epoll eventfd write errno %d", errno);
            break;
        }
        ep_sent_events++;
        if ((ep_sent_n & 15) == 0) usleep(200);
    }
    unsigned char end = EP_END;
    if (write(ep_pipe[1], &end, 1) != 1) bad("epoll end write errno %d", errno);
    return NULL;
}

static void ep_drain(void) {
    uint64_t v;
    while (read(ep_efd, &v, sizeof v) == sizeof v) ep_got_events += (long)v;
    if (errno != EAGAIN) bad("epoll eventfd read errno %d", errno);
}

static void *ep_waiter(void *arg) {
    (void)arg;
    int open = 1;
    while (open) {
        struct epoll_event evs[4];
        int n = epoll_wait(ep_fd, evs, 4, -1);
        if (n < 0 && errno == EINTR) continue;
        if (n <= 0) {
            bad("epoll_wait returned %d errno %d", n, errno);
            break;
        }
        ep_waits++;
        for (int i = 0; i < n; i++) {
            if (evs[i].data.u32 == 1) {
                ep_drain();
                continue;
            }
            unsigned char buf[256];
            ssize_t got = read(ep_pipe[0], buf, sizeof buf);
            if (got <= 0) {
                bad("epoll pipe read %zd errno %d", got, errno);
                open = 0;
                break;
            }
            for (ssize_t k = 0; k < got; k++) {
                if (buf[k] == EP_END) {
                    open = 0;
                } else {
                    ep_got_n++;
                    ep_got_sum += buf[k];
                }
            }
        }
    }
    ep_drain();
    return NULL;
}

#define FAULTERS 4
#define FAULT_ROUNDS 400

static long fault_bad[FAULTERS];
static long fault_ok[FAULTERS];
static long fault_refused[FAULTERS];

static void *fault_worker(void *arg) {
    long i = (long)arg;
    char *region = mmap(NULL, 3 * 4096, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (region == MAP_FAILED) {
        fault_bad[i]++;
        return NULL;
    }
    char *mid = region + 4096;
    for (int round = 0; round < FAULT_ROUNDS; round++) {
        if (munmap(mid, 4096) != 0) fault_bad[i]++;
        errno = 0;
        if (syscall(SYS_clock_gettime, CLOCK_MONOTONIC, mid) != -1 || errno != EFAULT) fault_bad[i]++;
        else fault_refused[i]++;
        errno = 0;
        if (syscall(SYS_futex, mid, FUTEX_WAIT | FUTEX_PRIVATE_FLAG, 0, NULL, NULL, 0) != -1 || errno != EFAULT) fault_bad[i]++;
        else fault_refused[i]++;
        errno = 0;
        if (syscall(SYS_getcpu, (unsigned *)mid, NULL, NULL) != -1 || errno != EFAULT) fault_bad[i]++;
        else fault_refused[i]++;
        if (mmap(mid, 4096, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED, -1, 0) != mid) {
            fault_bad[i]++;
            break;
        }
        struct timespec *ts = (struct timespec *)mid;
        if (syscall(SYS_clock_gettime, CLOCK_MONOTONIC, ts) != 0 || ts->tv_nsec < 0 || ts->tv_nsec >= 1000000000L || ts->tv_sec < 0) fault_bad[i]++;
        else fault_ok[i]++;
    }
    munmap(region, 3 * 4096);
    return NULL;
}

static void fault_check(void) {
    pthread_t th[FAULTERS];
    for (long i = 0; i < FAULTERS; i++) pthread_create(&th[i], NULL, fault_worker, (void *)i);
    long ok = 0, wrong = 0, refused = 0;
    for (int i = 0; i < FAULTERS; i++) {
        pthread_join(th[i], NULL);
        ok += fault_ok[i];
        wrong += fault_bad[i];
        refused += fault_refused[i];
    }
    if (wrong) bad("%ld calls on unmapped or fresh pages gave the wrong answer", wrong);
    printf("smpstress: %ld calls stored into fresh pages, %ld refused unmapped ones\n", ok, refused);
}

static void ids_check(void) {
    pid_t pid = getpid(), tid = (pid_t)syscall(SYS_gettid);
    if (getpid() != pid) bad("getpid changed");
    if (tid <= 0) bad("gettid returned %d", tid);
    if (getuid() != getuid() || geteuid() != geteuid()) bad("getuid is unstable");
    unsigned cpu = 99, node = 99;
    if (syscall(SYS_getcpu, &cpu, &node, NULL) != 0 || cpu > 63 || node != 0) bad("getcpu gave cpu %u node %u", cpu, node);
}

static void *ids_worker(void *arg) {
    (void)arg;
    pid_t pid = getpid();
    pid_t tid = (pid_t)syscall(SYS_gettid);
    if (tid == pid) bad("a thread has the process id as its thread id");
    while (!done()) {
        for (int k = 0; k < 256; k++) {
            if (getpid() != pid || syscall(SYS_gettid) != tid) bad("ids changed under a thread");
            ids_check();
        }
        sched_yield();
    }
    return NULL;
}

static pthread_barrier_t touch_go, touch_done;
static char *volatile touch_region;
static long touch_rounds;

static void *toucher(void *arg) {
    long k = (long)arg, ps = sysconf(_SC_PAGESIZE);
    for (;;) {
        pthread_barrier_wait(&touch_go);
        char *r = touch_region;
        if (!r) break;
        for (long p = 0; p < TOUCH_PAGES; p++) {
            for (long w = k; w < 16; w += TOUCHERS) ((volatile uint64_t *)(r + p * ps))[w * 8] = ((uint64_t)p << 16) | (uint64_t)w | 1u << 8;
        }
        pthread_barrier_wait(&touch_done);
    }
    return NULL;
}

static void *touch_driver(void *arg) {
    (void)arg;
    long ps = sysconf(_SC_PAGESIZE);
    while (!done()) {
        char *r = mmap(NULL, TOUCH_PAGES * ps, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        if (r == MAP_FAILED) {
            bad("touch mmap errno %d", errno);
            break;
        }
        touch_region = r;
        pthread_barrier_wait(&touch_go);
        pthread_barrier_wait(&touch_done);
        for (long p = 0; p < TOUCH_PAGES; p++) {
            volatile uint64_t *page = (volatile uint64_t *)(r + p * ps);
            for (long w = 0; w < 16; w++) {
                uint64_t want = ((uint64_t)p << 16) | (uint64_t)w | 1u << 8;
                if (page[w * 8] != want) bad("touched page %ld word %ld holds %llx, expected %llx", p, w, (unsigned long long)page[w * 8], (unsigned long long)want);
                if (page[w * 8 + 1] != 0) bad("touched page %ld has a stray word", p);
            }
        }
        if (madvise(r, TOUCH_PAGES / 2 * ps, MADV_DONTNEED)) bad("touch madvise errno %d", errno);
        for (long p = 0; p < TOUCH_PAGES; p++) {
            uint64_t got = ((volatile uint64_t *)(r + p * ps))[0];
            if (got != (p < TOUCH_PAGES / 2 ? 0 : ((uint64_t)p << 16) | 1u << 8)) bad("page %ld holds %llx after madvise", p, (unsigned long long)got);
        }
        if (munmap(r, TOUCH_PAGES * ps)) bad("touch munmap errno %d", errno);
        touch_rounds++;
    }
    touch_region = NULL;
    pthread_barrier_wait(&touch_go);
    return NULL;
}

static volatile uint64_t *volatile shoot_page;
static atomic_int shoot_state, shoot_ack;
static long shoot_rounds, shoot_faults;
static __thread sigjmp_buf shoot_jump;
static __thread volatile int shoot_probing;

static void shoot_fault(int sig) {
    (void)sig;
    if (!shoot_probing) {
        signal(SIGSEGV, SIG_DFL);
        return;
    }
    shoot_probing = 0;
    siglongjmp(shoot_jump, 1);
}

static void *shoot_reader(void *arg) {
    (void)arg;
    uint64_t sum = 0;
    for (;;) {
        int st;
        while ((st = atomic_load(&shoot_state)) == 0) sched_yield();
        if (st < 0) return NULL;
        volatile uint64_t *pg = shoot_page;
        for (int k = 0; k < 64; k++) sum += pg[k & 7];
        atomic_store(&shoot_ack, 1);
        while ((st = atomic_load(&shoot_state)) == 1) sched_yield();
        if (st < 0) return NULL;
        if (sigsetjmp(shoot_jump, 1) == 0) {
            shoot_probing = 1;
            if (st == 2) pg[1] = sum;
            else sum += pg[2];
            shoot_probing = 0;
            bad("a %s page was still %s from another core", st == 2 ? "read-only" : "unmapped", st == 2 ? "writable" : "readable");
        } else {
            shoot_faults++;
        }
        atomic_store(&shoot_ack, 2);
        while (atomic_load(&shoot_state) >= 2) sched_yield();
    }
}

static void *shoot_driver(void *arg) {
    (void)arg;
    long ps = sysconf(_SC_PAGESIZE);
    struct sigaction sa = {.sa_handler = shoot_fault};
    sigaction(SIGSEGV, &sa, NULL);
    while (!done()) {
        uint64_t *pg = mmap(NULL, ps, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        if (pg == MAP_FAILED) {
            bad("shootdown mmap errno %d", errno);
            break;
        }
        for (int k = 0; k < 8; k++) pg[k] = (uint64_t)shoot_rounds + k;
        shoot_page = pg;
        atomic_store(&shoot_ack, 0);
        atomic_store(&shoot_state, 1);
        while (atomic_load(&shoot_ack) != 1) sched_yield();
        int gone = shoot_rounds & 1;
        if (gone ? munmap(pg, ps) : mprotect(pg, ps, PROT_READ)) bad("shootdown %s errno %d", gone ? "munmap" : "mprotect", errno);
        atomic_store(&shoot_state, gone ? 3 : 2);
        while (atomic_load(&shoot_ack) != 2) sched_yield();
        atomic_store(&shoot_state, 0);
        if (!gone && munmap(pg, ps)) bad("shootdown munmap errno %d", errno);
        shoot_rounds++;
    }
    atomic_store(&shoot_state, -1);
    return NULL;
}

static pthread_barrier_t file_go, file_mid, file_done;
static int file_fd = -1;
static volatile long file_round;
static long file_rounds;
static unsigned short file_seen[FILERS][RECORDS];
static uint64_t file_buf[RECORDS];

static uint64_t file_value(long round, long i, int second) {
    return ((uint64_t)round << 32) | ((uint64_t)second << 31) | (uint64_t)i;
}

static void *filer(void *arg) {
    long k = (long)arg;
    for (;;) {
        pthread_barrier_wait(&file_go);
        long round = file_round;
        if (round < 0) break;
        memset(file_seen[k], 0, sizeof file_seen[k]);
        uint64_t v;
        ssize_t got;
        while ((got = read(file_fd, &v, sizeof v)) == sizeof v) {
            long i = (long)(v & 0x7fffffff);
            if (i >= RECORDS || v != file_value(round, i, 0)) {
                bad("file read %llx in round %ld", (unsigned long long)v, round);
                break;
            }
            file_seen[k][i]++;
        }
        if (got < 0) bad("file read errno %d", errno);
        unsigned seed = (unsigned)(round * 7 + k);
        for (int j = 0; j < 64; j++) {
            long i = rand_r(&seed) % RECORDS;
            if (pread(file_fd, &v, sizeof v, i * 8) != sizeof v || v != file_value(round, i, 0)) bad("file pread of record %ld got %llx in round %ld", i, (unsigned long long)v, round);
        }
        pthread_barrier_wait(&file_mid);
        for (long i = k; i < RECORDS; i += FILERS) {
            v = file_value(round, i, 1);
            if (pwrite(file_fd, &v, sizeof v, i * 8) != sizeof v) {
                bad("file pwrite errno %d", errno);
                break;
            }
        }
        pthread_barrier_wait(&file_done);
    }
    return NULL;
}

static void *file_driver(void *arg) {
    (void)arg;
    long round = 1;
    while (!done()) {
        for (long i = 0; i < RECORDS; i++) file_buf[i] = file_value(round, i, 0);
        if (pwrite(file_fd, file_buf, sizeof file_buf, 0) != sizeof file_buf || lseek(file_fd, 0, SEEK_SET) != 0) {
            bad("file setup errno %d", errno);
            break;
        }
        file_round = round;
        pthread_barrier_wait(&file_go);
        pthread_barrier_wait(&file_done);
        for (long i = 0; i < RECORDS; i++) {
            int seen = 0;
            for (int k = 0; k < FILERS; k++) seen += file_seen[k][i];
            if (seen != 1) {
                bad("file record %ld read %d times in round %ld", i, seen, round);
                break;
            }
        }
        if (pread(file_fd, file_buf, sizeof file_buf, 0) != sizeof file_buf) bad("file check pread errno %d", errno);
        for (long i = 0; i < RECORDS; i++) {
            if (file_buf[i] != file_value(round, i, 1)) {
                bad("file record %ld holds %llx after pwrite in round %ld", i, (unsigned long long)file_buf[i], round);
                break;
            }
        }
        file_rounds++;
        round++;
    }
    file_round = -1;
    pthread_barrier_wait(&file_go);
    return NULL;
}

static void *sock_echo(void *arg) {
    int fd = *(int *)arg;
    uint64_t v;
    while (read(fd, &v, sizeof v) == sizeof v) {
        if (write(fd, &v, sizeof v) != sizeof v) {
            bad("socket echo write errno %d", errno);
            break;
        }
    }
    return NULL;
}

static int tcp_listen_fd = -1;
static uint64_t tcp_sent;
static uint64_t tcp_got;
static long tcp_polls;

static void *tcp_sender(void *arg) {
    int fd = (int)(long)arg;
    uint64_t buf[64];
    uint64_t v = 0;
    while (!done()) {
        int k = (int)(v % 61) + 1;
        for (int i = 0; i < k; i++) buf[i] = ++v;
        size_t len = (size_t)k * sizeof buf[0], off = 0;
        while (off < len) {
            ssize_t n = write(fd, (char *)buf + off, len - off);
            if (n <= 0) {
                bad("tcp send %zd errno %d", n, errno);
                tcp_sent = v;
                close(fd);
                return NULL;
            }
            off += (size_t)n;
        }
    }
    tcp_sent = v;
    shutdown(fd, SHUT_WR);
    close(fd);
    return NULL;
}

static void *tcp_receiver(void *arg) {
    (void)arg;
    struct pollfd lp = {.fd = tcp_listen_fd, .events = POLLIN};
    if (poll(&lp, 1, 10000) != 1 || !(lp.revents & POLLIN)) {
        bad("tcp listener never became readable");
        return NULL;
    }
    int fd = accept4(tcp_listen_fd, NULL, NULL, SOCK_NONBLOCK);
    if (fd < 0) {
        bad("tcp accept errno %d", errno);
        return NULL;
    }
    unsigned char buf[3000];
    unsigned char part[8];
    size_t have = 0;
    uint64_t want = 1;
    for (;;) {
        ssize_t n = recv(fd, buf, sizeof buf, 0);
        if (n == 0) break;
        if (n < 0) {
            if (errno != EAGAIN) {
                bad("tcp recv errno %d", errno);
                break;
            }
            struct pollfd p = {.fd = fd, .events = POLLIN};
            if (poll(&p, 1, 20000) != 1) {
                bad("tcp poll gave nothing for 20 s at record %llu", (unsigned long long)want);
                break;
            }
            tcp_polls++;
            continue;
        }
        for (ssize_t i = 0; i < n; i++) {
            part[have++] = buf[i];
            if (have == 8) {
                uint64_t v;
                memcpy(&v, part, 8);
                if (v != want) {
                    bad("tcp record %llu where %llu was due", (unsigned long long)v, (unsigned long long)want);
                    close(fd);
                    tcp_got = want - 1;
                    return NULL;
                }
                want++;
                have = 0;
            }
        }
    }
    tcp_got = want - 1;
    close(fd);
    return NULL;
}

#define MIX_DIR "/tmp/smpstress.n"
static int mix_seq[2] = {-1, -1}, mix_udp_rx = -1, mix_udp_tx = -1, mix_note = -1, mix_ack[2] = {-1, -1};
static long mix_rounds;
static struct sockaddr_in mix_to;

static void *mix_sender(void *arg) {
    (void)arg;
    char path[64];
    for (long v = 1; !done(); v++) {
        snprintf(path, sizeof path, MIX_DIR "/f%ld", v & 7);
        int f = open(path, O_CREAT | O_WRONLY, 0600);
        if (f < 0 || send(mix_seq[0], &v, sizeof v, 0) != sizeof v || sendto(mix_udp_tx, &v, sizeof v, 0, (struct sockaddr *)&mix_to, sizeof mix_to) != sizeof v) {
            bad("mix send %ld errno %d", v, errno);
            break;
        }
        close(f);
        unlink(path);
        char c;
        struct pollfd p = {mix_ack[0], POLLIN, 0};
        if (poll(&p, 1, 10000) != 1 || read(mix_ack[0], &c, 1) != 1) {
            bad("mix round %ld never acknowledged", v);
            break;
        }
        mix_rounds = v;
    }
    shutdown(mix_seq[0], SHUT_RDWR);
    return NULL;
}

static void *mix_receiver(void *arg) {
    (void)arg;
    char buf[4096];
    for (long v = 1;; v++) {
        int got = 0;
        while (got != 7) {
            struct pollfd p[3] = {{mix_seq[1], POLLIN, 0}, {mix_udp_rx, POLLIN, 0}, {mix_note, POLLIN, 0}};
            int n = poll(p, 3, 10000);
            if (n <= 0) {
                if (!done()) bad("mix poll gave nothing for 10 s in round %ld (have %d)", v, got);
                return NULL;
            }
            if (p[0].revents & POLLHUP) return NULL;
            long x = 0;
            if (p[0].revents & POLLIN) {
                if (recv(mix_seq[1], &x, sizeof x, 0) != sizeof x || x != v) {
                    bad("mix seqpacket gave %ld in round %ld", x, v);
                    return NULL;
                }
                got |= 1;
            }
            if (p[1].revents & POLLIN) {
                if (recv(mix_udp_rx, &x, sizeof x, 0) != sizeof x || x != v) {
                    bad("mix UDP gave %ld in round %ld", x, v);
                    return NULL;
                }
                got |= 2;
            }
            if (p[2].revents & POLLIN) {
                ssize_t r = read(mix_note, buf, sizeof buf);
                for (ssize_t at = 0; at + (ssize_t)sizeof(struct inotify_event) <= r;) {
                    struct inotify_event *e = (struct inotify_event *)(buf + at);
                    if (e->mask & IN_CREATE) got |= 4;
                    at += sizeof(struct inotify_event) + e->len;
                }
            }
        }
        if (write(mix_ack[1], "k", 1) != 1) return NULL;
    }
}

static atomic_long path_seq;
static long path_checks[STATTERS];
static long path_changes;

static long path_size(long seq) {
    return 1000 + (seq / 2) % 4096;
}

static void *path_mutator(void *arg) {
    (void)arg;
    long k = 0;
    while (!done()) {
        k++;
        atomic_store(&path_seq, 2 * k - 1);
        if (k % 2) {
            if (unlink(PATH_DIR "/a")) bad("path unlink errno %d", errno);
        } else {
            int fd = open(PATH_DIR "/n", O_WRONLY | O_CREAT | O_TRUNC, 0600);
            if (fd < 0 || ftruncate(fd, path_size(2 * k)) || close(fd) || rename(PATH_DIR "/n", PATH_DIR "/a")) bad("path replace errno %d", errno);
        }
        atomic_store(&path_seq, 2 * k);
        path_changes++;
    }
    return NULL;
}

static void *statter(void *arg) {
    long me = (long)arg;
    struct stat st;
    while (!done()) {
        long s0 = atomic_load(&path_seq);
        int got = stat(PATH_DIR "/a", &st);
        int err = errno;
        int ok = access(PATH_DIR "/a", R_OK);
        int aerr = errno;
        long s1 = atomic_load(&path_seq);
        struct stat other;
        if (stat(PATH_DIR "/missing", &other) == 0 || errno != ENOENT) bad("stat of a missing file did not give ENOENT");
        if (stat(PATH_DIR, &other) || !S_ISDIR(other.st_mode)) bad("stat of the folder failed errno %d", errno);
        if (s0 % 2 || s0 != s1) continue;
        int present = (s0 / 2) % 2 == 0;
        if (present && (got || !S_ISREG(st.st_mode) || ok)) bad("stat/access of a present file gave %d/%d errno %d/%d at seq %ld", got, ok, err, aerr, s0);
        if (present && !got && st.st_size != path_size(s0)) bad("stat gave size %ld, wanted %ld at seq %ld", (long)st.st_size, path_size(s0), s0);
        if (!present && (got != -1 || err != ENOENT || ok != -1 || aerr != ENOENT)) bad("stat/access of a removed file gave %d/%d errno %d/%d at seq %ld", got, ok, err, aerr, s0);
        path_checks[me]++;
    }
    return NULL;
}

static int rounds_only(int seconds) {
    long half = seconds * 500000L;
    if (pipe(pipers[0].out) || pipe(pipers[0].back)) bad("pipe failed errno %d", errno);
    deadline_us = now_us() + half;
    long t0 = now_us();
    pthread_t e, d;
    pthread_create(&e, NULL, pipe_echo, &pipers[0]);
    pthread_create(&d, NULL, pipe_driver, &pipers[0]);
    pthread_join(d, NULL);
    pthread_join(e, NULL);
    long pipe_us = now_us() - t0, pipes = pipers[0].rounds;
    int sv[2];
    if (socketpair(AF_UNIX, SOCK_STREAM, 0, sv)) bad("socketpair failed errno %d", errno);
    pthread_create(&e, NULL, sock_echo, &sv[1]);
    deadline_us = now_us() + half;
    t0 = now_us();
    uint64_t k = 0, got;
    while (!done()) {
        if (write(sv[0], &k, sizeof k) != sizeof k || read(sv[0], &got, sizeof got) != sizeof got || got != k) {
            bad("socket round %llu failed errno %d", (unsigned long long)k, errno);
            break;
        }
        k++;
    }
    long sock_us = now_us() - t0;
    shutdown(sv[0], SHUT_WR);
    pthread_join(e, NULL);
    if (pipes == 0 || k == 0) bad("a round trip made no progress");
    printf("smpstress: rounds: pipe %ld (%ld us each), socket %llu (%llu us each)\n", pipes, pipe_us / (pipes ? pipes : 1), (unsigned long long)k, (unsigned long long)(sock_us / (k ? k : 1)));
    puts(atomic_load(&failures) ? "smpstress: failures" : "smpstress: all ok");
    return atomic_load(&failures) ? 1 : 0;
}

int main(int argc, char **argv) {
    int seconds = argc > 1 ? atoi(argv[1]) : 30;
    setvbuf(stdout, NULL, _IOLBF, 0);
    if (argc > 2 && !strcmp(argv[2], "rounds")) return rounds_only(seconds);
    printf("smpstress: %ld cores online, %d s\n", sysconf(_SC_NPROCESSORS_ONLN), seconds);
    ids_check();
    fault_check();
    long bit_us = bit_check();
    long sig_us = signal_check();
    deadline_us = now_us() + seconds * 1000000L;
    pthread_t th[64];
    int n = 0;
    for (long i = 0; i < COUNTERS; i++) pthread_create(&th[n++], NULL, count_worker, (void *)i);
    pthread_t prod[PRODUCERS], cons[CONSUMERS];
    for (long i = 0; i < PRODUCERS; i++) pthread_create(&prod[i], NULL, producer, (void *)i);
    for (long i = 0; i < CONSUMERS; i++) pthread_create(&cons[i], NULL, consumer, (void *)i);
    for (long i = 0; i < 2; i++) pthread_create(&th[n++], NULL, pinger, (void *)i);
    for (int i = 0; i < 2; i++) pthread_create(&th[n++], NULL, timed_worker, NULL);
    pthread_t echo[PIPES], drive[PIPES];
    for (int i = 0; i < PIPES; i++) {
        if (pipe(pipers[i].out) || pipe(pipers[i].back)) bad("pipe failed errno %d", errno);
        pthread_create(&echo[i], NULL, pipe_echo, &pipers[i]);
        pthread_create(&drive[i], NULL, pipe_driver, &pipers[i]);
    }
    if (pipe2(fan, O_NONBLOCK) || fcntl(fan[1], F_SETFL, 0)) bad("fan pipe failed errno %d", errno);
    pthread_t fw, fr[FANS];
    for (long i = 0; i < FANS; i++) pthread_create(&fr[i], NULL, fan_reader, (void *)i);
    pthread_create(&fw, NULL, fan_writer, NULL);
    if (socketpair(AF_UNIX, SOCK_STREAM, 0, sp)) bad("socketpair failed errno %d", errno);
    sp_pass = fan[0];
    pthread_t ss, sr;
    pthread_create(&sr, NULL, sock_receiver, NULL);
    pthread_create(&ss, NULL, sock_sender, NULL);
    efd = eventfd(0, 0);
    if (efd < 0) bad("eventfd failed errno %d", errno);
    pthread_t ew[EVENTERS], er;
    pthread_create(&er, NULL, event_reader, NULL);
    for (long i = 0; i < EVENTERS; i++) pthread_create(&ew[i], NULL, event_writer, (void *)i);
    pthread_create(&th[n++], NULL, ids_worker, NULL);
    pthread_create(&th[n++], NULL, ids_worker, NULL);
    ep_fd = epoll_create1(0);
    ep_efd = eventfd(0, EFD_NONBLOCK);
    if (ep_fd < 0 || ep_efd < 0 || pipe(ep_pipe)) bad("epoll setup errno %d", errno);
    struct epoll_event ev_pipe = {.events = EPOLLIN, .data.u32 = 0};
    struct epoll_event ev_count = {.events = EPOLLIN | EPOLLET, .data.u32 = 1};
    if (epoll_ctl(ep_fd, EPOLL_CTL_ADD, ep_pipe[0], &ev_pipe) || epoll_ctl(ep_fd, EPOLL_CTL_ADD, ep_efd, &ev_count)) bad("epoll_ctl errno %d", errno);
    pthread_create(&th[n++], NULL, ep_waiter, NULL);
    pthread_create(&th[n++], NULL, ep_writer, NULL);
    pthread_barrier_init(&touch_go, NULL, TOUCHERS + 1);
    pthread_barrier_init(&touch_done, NULL, TOUCHERS + 1);
    for (long i = 0; i < TOUCHERS; i++) pthread_create(&th[n++], NULL, toucher, (void *)i);
    pthread_create(&th[n++], NULL, touch_driver, NULL);
    pthread_create(&th[n++], NULL, shoot_reader, NULL);
    pthread_create(&th[n++], NULL, shoot_driver, NULL);
    const char *file_path = "smpstress.dat";
    file_fd = open(file_path, O_RDWR | O_CREAT | O_TRUNC, 0600);
    if (file_fd < 0) file_fd = open(file_path = "/tmp/smpstress.dat", O_RDWR | O_CREAT | O_TRUNC, 0600);
    if (file_fd < 0) bad("file open errno %d", errno);
    printf("smpstress: file at %s\n", file_path);
    pthread_barrier_init(&file_go, NULL, FILERS + 1);
    pthread_barrier_init(&file_mid, NULL, FILERS);
    pthread_barrier_init(&file_done, NULL, FILERS + 1);
    for (long i = 0; i < FILERS; i++) pthread_create(&th[n++], NULL, filer, (void *)i);
    pthread_create(&th[n++], NULL, file_driver, NULL);
    pthread_t mix_tx = 0, mix_rx = 0;
    mkdir(MIX_DIR, 0700);
    socklen_t mix_len = sizeof mix_to;
    mix_to = (struct sockaddr_in){.sin_family = AF_INET, .sin_addr.s_addr = htonl(INADDR_LOOPBACK)};
    mix_udp_rx = socket(AF_INET, SOCK_DGRAM, 0);
    mix_udp_tx = socket(AF_INET, SOCK_DGRAM, 0);
    mix_note = inotify_init1(IN_NONBLOCK);
    if (socketpair(AF_UNIX, SOCK_SEQPACKET, 0, mix_seq) || pipe(mix_ack) || mix_udp_rx < 0 || mix_udp_tx < 0 || mix_note < 0 || inotify_add_watch(mix_note, MIX_DIR, IN_CREATE) < 0 || bind(mix_udp_rx, (struct sockaddr *)&mix_to, sizeof mix_to) || getsockname(mix_udp_rx, (struct sockaddr *)&mix_to, &mix_len)) {
        bad("mix setup errno %d", errno);
    } else {
        pthread_create(&mix_rx, NULL, mix_receiver, NULL);
        pthread_create(&mix_tx, NULL, mix_sender, NULL);
    }
    pthread_t tcp_tx = 0, tcp_rx = 0;
    tcp_listen_fd = socket(AF_INET, SOCK_STREAM, 0);
    struct sockaddr_in tcp_at = {.sin_family = AF_INET, .sin_addr.s_addr = htonl(INADDR_LOOPBACK)};
    socklen_t tcp_len = sizeof tcp_at;
    int tcp_out = socket(AF_INET, SOCK_STREAM, 0);
    if (tcp_listen_fd < 0 || tcp_out < 0 || bind(tcp_listen_fd, (struct sockaddr *)&tcp_at, sizeof tcp_at) || listen(tcp_listen_fd, 4) || getsockname(tcp_listen_fd, (struct sockaddr *)&tcp_at, &tcp_len)) {
        bad("tcp setup errno %d", errno);
    } else {
        if (tcp_at.sin_addr.s_addr != htonl(INADDR_LOOPBACK)) bad("getsockname gave %s for a listener bound to 127.0.0.1", inet_ntoa(tcp_at.sin_addr));
        pthread_create(&tcp_rx, NULL, tcp_receiver, NULL);
        if (connect(tcp_out, (struct sockaddr *)&tcp_at, sizeof tcp_at)) bad("tcp connect errno %d", errno);
        else pthread_create(&tcp_tx, NULL, tcp_sender, (void *)(long)tcp_out);
    }
    mkdir(PATH_DIR, 0700);
    int pfd = open(PATH_DIR "/a", O_WRONLY | O_CREAT | O_TRUNC, 0600);
    if (pfd < 0 || ftruncate(pfd, path_size(0)) || close(pfd)) bad("path setup errno %d", errno);
    for (long i = 0; i < STATTERS; i++) pthread_create(&th[n++], NULL, statter, (void *)i);
    pthread_create(&th[n++], NULL, path_mutator, NULL);
    long started = now_us();
    while (now_us() < deadline_us) {
        usleep(200000);
    }
    atomic_store(&stop, 1);
    for (int i = 0; i < PRODUCERS; i++) pthread_join(prod[i], NULL);
    pthread_mutex_lock(&q_lock);
    q_closed = 1;
    pthread_cond_broadcast(&q_full);
    pthread_cond_broadcast(&q_empty);
    pthread_mutex_unlock(&q_lock);
    for (int i = 0; i < CONSUMERS; i++) pthread_join(cons[i], NULL);
    for (int i = 0; i < PIPES; i++) {
        pthread_join(drive[i], NULL);
        pthread_join(echo[i], NULL);
    }
    pthread_join(fw, NULL);
    for (int i = 0; i < FANS; i++) pthread_join(fr[i], NULL);
    pthread_join(ss, NULL);
    pthread_join(sr, NULL);
    for (int i = 0; i < EVENTERS; i++) pthread_join(ew[i], NULL);
    uint64_t end = (uint64_t)1 << 40;
    if (write(efd, &end, sizeof end) != sizeof end) bad("eventfd end write errno %d", errno);
    pthread_join(er, NULL);
    for (int i = 0; i < n; i++) pthread_join(th[i], NULL);
    long wall = now_us() - started;
    close(file_fd);
    unlink(file_path);
    unlink(PATH_DIR "/a");
    unlink(PATH_DIR "/n");
    rmdir(PATH_DIR);
    if (mix_tx) pthread_join(mix_tx, NULL);
    if (mix_rx) pthread_join(mix_rx, NULL);
    rmdir(MIX_DIR);
    if (tcp_tx) pthread_join(tcp_tx, NULL);
    if (tcp_rx) pthread_join(tcp_rx, NULL);
    if (tcp_listen_fd >= 0) close(tcp_listen_fd);
    if (tcp_got != tcp_sent) bad("tcp sent %llu records, received %llu", (unsigned long long)tcp_sent, (unsigned long long)tcp_got);
    long paths = 0;
    for (int i = 0; i < STATTERS; i++) paths += path_checks[i];
    long sum = 0;
    for (int i = 0; i < COUNTERS; i++) sum += counted[i];
    if (sum != counter) bad("mutex counter %ld, threads counted %ld", counter, sum);
    long ps = 0, cs = 0, pn = 0, cn = 0;
    for (int i = 0; i < PRODUCERS; i++) ps += produced_sum[i], pn += produced_n[i];
    for (int i = 0; i < CONSUMERS; i++) cs += consumed_sum[i], cn += consumed_n[i];
    if (ps != cs || pn != cn) bad("queue produced %ld items (sum %ld), consumed %ld (sum %ld)", pn, ps, cn, cs);
    if (ping_seq != pings[0] + pings[1]) bad("ping-pong counted %ld, threads %ld", ping_seq, pings[0] + pings[1]);
    long sent = 0, rounds = 0;
    for (int i = 0; i < EVENTERS; i++) sent += event_sent[i];
    if (sent != event_got) bad("eventfd sent %ld, read %ld", sent, event_got);
    for (int i = 0; i < PIPES; i++) rounds += pipers[i].rounds;
    long fans = 0, fsum = 0;
    for (int i = 0; i < FANS; i++) fans += fan_n[i], fsum += fan_sum[i];
    if (fans != fan_written || fsum != fan_written * (fan_written + 1) / 2) bad("fan wrote %ld, readers got %ld (sum %ld)", fan_written, fans, fsum);
    if (sp_got != sp_sent) bad("socket sent %ld records, received %ld", sp_sent, sp_got);
    if (ep_got_n != ep_sent_n || ep_got_sum != ep_sent_sum || ep_got_events != ep_sent_events) bad("epoll pipe sent %ld (sum %ld), got %ld (sum %ld); eventfd sent %ld, got %ld", ep_sent_n, ep_sent_sum, ep_got_n, ep_got_sum, ep_sent_events, ep_got_events);
    if (counter == 0 || cn == 0 || ping_seq < 10 || rounds == 0 || event_got == 0 || timed_waits == 0 || fans == 0 || sp_got == 0 || touch_rounds == 0 || file_rounds == 0 || ep_waits == 0 || paths == 0 || path_changes == 0 || tcp_got == 0 || mix_rounds == 0 || shoot_rounds == 0) bad("a worker made no progress");
    printf("smpstress: %ld ms: mutex %ld, queue %ld, ping-pong %ld, timed waits %ld, pipe rounds %ld, events %ld, fan %ld, socket %ld (%ld fds), touch %ld, file %ld, epoll %ld waits %ld\n", wall / 1000, counter, cn, ping_seq, timed_waits, rounds, event_got, fans, sp_got, sp_rights, touch_rounds, file_rounds, ep_got_n, ep_waits);
    printf("smpstress: paths checked %ld across %ld changes\n", paths, path_changes);
    printf("smpstress: tcp %llu records in order after %ld waits\n", (unsigned long long)tcp_got, tcp_polls);
    printf("smpstress: %ld rounds of seqpacket, UDP and inotify waits\n", mix_rounds);
    printf("smpstress: %ld mprotect and munmap rounds seen from another core, %ld faults\n", shoot_rounds, shoot_faults);
    if (shoot_faults != shoot_rounds) bad("%ld shootdown rounds but %ld faults", shoot_rounds, shoot_faults);
    printf("smpstress: bitset wake took %ld us, signal ended a futex wait in %ld us\n", bit_us, sig_us);
    if (atomic_load(&failures)) {
        printf("smpstress: %d failures\n", atomic_load(&failures));
    } else {
        printf("smpstress: all ok\n");
    }
    return atomic_load(&failures) ? 1 : 0;
}
