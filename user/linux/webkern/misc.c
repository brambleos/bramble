#include "common.h"

#include <dlfcn.h>
#include <linux/futex.h>
#include <linux/netlink.h>
#include <linux/rtnetlink.h>
#include <sys/inotify.h>
#include <sys/random.h>
#include <sys/resource.h>
#include <sys/sysinfo.h>

#define THREADS 150
#define BLOB (60ul << 20)

static void randomness(void) {
    unsigned char a[32] = {0}, b[32] = {0};
    check(getrandom(a, sizeof a, 0) == 32, "getrandom 32 bytes");
    check(getrandom(b, sizeof b, GRND_NONBLOCK) == 32, "getrandom GRND_NONBLOCK");
    int zero = 1;
    for (int i = 0; i < 32; i++) zero = zero && a[i] == 0;
    check(!zero && memcmp(a, b, 32) != 0, "the bytes are not zero and differ between calls");
    char *big = malloc(1 << 20);
    ssize_t n = getrandom(big, 1 << 20, 0);
    check(n > 0, "getrandom of 1 MiB returns %zd bytes", n);
    free(big);
    errno = 0;
    n = getrandom(a, sizeof a, 0x100);
    check(n < 0 && errno == EINVAL, "getrandom with an unknown flag gives EINVAL");
    int fd = open("/dev/urandom", O_RDONLY | O_CLOEXEC);
    check(fd >= 0 && read(fd, a, 32) == 32, "/dev/urandom reads");
    close(fd);
}

static long ns(clockid_t c) {
    struct timespec t;
    if (clock_gettime(c, &t) != 0) return -1;
    return t.tv_sec * 1000000000L + t.tv_nsec;
}

static void burn(long ms) {
    long end = now_us() + ms * 1000;
    volatile unsigned long x = 0;
    while (now_us() < end) x++;
}

static atomic_int burn_stop;

static void *burner(void *arg) {
    (void)arg;
    volatile unsigned long x = 0;
    while (!atomic_load(&burn_stop)) x++;
    return NULL;
}

static atomic_long latest;
static atomic_int backwards;

static void *mono_reader(void *arg) {
    pin((int)(long)arg);
    for (int i = 0; i < 100000; i++) {
        long seen = atomic_load(&latest);
        long t = ns(CLOCK_MONOTONIC);
        if (t < seen) atomic_fetch_add(&backwards, 1);
        long cur = atomic_load(&latest);
        while (cur < t && !atomic_compare_exchange_weak(&latest, &cur, t)) {}
    }
    return NULL;
}

#if defined(__aarch64__)
static void counter(void) {
    pid_t pid = fork();
    if (pid == 0) {
        unsigned long f, a, b;
        __asm__ volatile("mrs %0, cntfrq_el0" : "=r"(f));
        __asm__ volatile("isb\nmrs %0, cntvct_el0" : "=r"(a));
        sleep_ms(5);
        __asm__ volatile("isb\nmrs %0, cntvct_el0" : "=r"(b));
        _exit(f > 0 && b > a ? 0 : 1);
    }
    int status = -1;
    waitpid(pid, &status, 0);
    check(WIFEXITED(status) && WEXITSTATUS(status) == 0, "CNTFRQ_EL0 and CNTVCT_EL0 read from EL0, as V8's and abseil's cycle clocks do (status %#x)", status);
}
#else
static void counter(void) {
    pid_t pid = fork();
    if (pid == 0) {
        unsigned long a, b, lo, hi;
        __asm__ volatile("rdtsc" : "=a"(lo), "=d"(hi));
        a = (hi << 32) | lo;
        sleep_ms(5);
        __asm__ volatile("rdtsc" : "=a"(lo), "=d"(hi));
        b = (hi << 32) | lo;
        _exit(b > a ? 0 : 1);
    }
    int status = -1;
    waitpid(pid, &status, 0);
    check(WIFEXITED(status) && WEXITSTATUS(status) == 0, "RDTSC reads from user mode, as V8's and abseil's cycle clocks do (status %#x)", status);
}
#endif

static void clocks(void) {
    counter();
    static const struct { clockid_t id; const char *name; } ids[] = {
        { CLOCK_REALTIME, "REALTIME" }, { CLOCK_MONOTONIC, "MONOTONIC" }, { CLOCK_PROCESS_CPUTIME_ID, "PROCESS_CPUTIME_ID" },
        { CLOCK_THREAD_CPUTIME_ID, "THREAD_CPUTIME_ID" }, { CLOCK_MONOTONIC_RAW, "MONOTONIC_RAW" }, { CLOCK_REALTIME_COARSE, "REALTIME_COARSE" },
        { CLOCK_MONOTONIC_COARSE, "MONOTONIC_COARSE" }, { CLOCK_BOOTTIME, "BOOTTIME" },
    };
    for (size_t i = 0; i < sizeof ids / sizeof ids[0]; i++) {
        struct timespec t, r;
        int g = clock_gettime(ids[i].id, &t);
        int e = g ? errno : 0;
        int s = clock_getres(ids[i].id, &r);
        errno = e;
        check(g == 0 && s == 0 && r.tv_sec == 0 && r.tv_nsec > 0 && r.tv_nsec <= 10000000, "clock_gettime and clock_getres for CLOCK_%s", ids[i].name);
    }
    check(ns(CLOCK_BOOTTIME) >= ns(CLOCK_MONOTONIC) - 1000000, "BOOTTIME is not behind MONOTONIC");
    long th0 = ns(CLOCK_THREAD_CPUTIME_ID), pr0 = ns(CLOCK_PROCESS_CPUTIME_ID), w0 = now_us();
    pthread_t t;
    atomic_store(&burn_stop, 0);
    pthread_create(&t, NULL, burner, NULL);
    burn(150);
    long th = ns(CLOCK_THREAD_CPUTIME_ID) - th0;
    clockid_t other;
    int got = pthread_getcpuclockid(t, &other);
    long other_ns = got == 0 ? ns(other) : -1;
    long pr = ns(CLOCK_PROCESS_CPUTIME_ID) - pr0;
    atomic_store(&burn_stop, 1);
    pthread_join(t, NULL);
    long wall = now_us() - w0;
    check(th0 >= 0 && th >= 10000000L && th <= wall * 1000 + 20000000L, "THREAD_CPUTIME_ID counts this thread's work (%ld ms in %ld ms)", th / 1000000, wall / 1000);
    check(pr0 >= 0 && pr >= th + 5000000L, "PROCESS_CPUTIME_ID counts both busy threads (%ld ms against %ld ms wall)", pr / 1000000, wall / 1000);
    check(got == 0 && other_ns > 5000000L, "pthread_getcpuclockid gives another thread's CPU clock (%ld ms)", other_ns / 1000000);
    clockid_t pc;
    check(clock_getcpuclockid(getpid(), &pc) == 0 && ns(pc) > 0, "clock_getcpuclockid for this process");
    struct rusage ru;
    check(getrusage(RUSAGE_THREAD, &ru) == 0, "getrusage RUSAGE_THREAD");

    atomic_store(&latest, 0);
    atomic_store(&backwards, 0);
    int n = cores();
    pthread_t r[8];
    for (int i = 0; i < n && i < 8; i++) pthread_create(&r[i], NULL, mono_reader, (void *)(long)i);
    for (int i = 0; i < n && i < 8; i++) pthread_join(r[i], NULL);
    check(atomic_load(&backwards) == 0, "CLOCK_MONOTONIC never goes backwards between %d cores (%d times)", n, atomic_load(&backwards));

    pid_t pid = fork();
    if (pid == 0) {
        alarm(3);
        struct timespec until;
        clock_gettime(CLOCK_MONOTONIC, &until);
        until.tv_nsec += 40000000;
        if (until.tv_nsec >= 1000000000) {
            until.tv_sec++;
            until.tv_nsec -= 1000000000;
        }
        long a = now_ms();
        int e = clock_nanosleep(CLOCK_MONOTONIC, TIMER_ABSTIME, &until, NULL);
        long el = now_ms() - a;
        _exit(e == 0 && el >= 35 && el < 1000 ? 0 : 1);
    }
    int st = -1;
    waitpid(pid, &st, 0);
    check(WIFEXITED(st) && WEXITSTATUS(st) == 0, "clock_nanosleep TIMER_ABSTIME on MONOTONIC sleeps until the given time (status %#x)", st);
    pid = fork();
    if (pid == 0) {
        alarm(3);
        struct timespec until;
        clock_gettime(CLOCK_REALTIME, &until);
        until.tv_nsec += 40000000;
        if (until.tv_nsec >= 1000000000) {
            until.tv_sec++;
            until.tv_nsec -= 1000000000;
        }
        long a = now_ms();
        int e = clock_nanosleep(CLOCK_REALTIME, TIMER_ABSTIME, &until, NULL);
        long el = now_ms() - a;
        _exit(e == 0 && el >= 35 && el < 1000 ? 0 : 1);
    }
    waitpid(pid, &st, 0);
    check(WIFEXITED(st) && WEXITSTATUS(st) == 0, "clock_nanosleep TIMER_ABSTIME on REALTIME (status %#x)", st);
}

static long futex(atomic_int *at, int op, int val, const struct timespec *ts, int *other, int val3) {
    return syscall(SYS_futex, at, op, val, ts, other, val3);
}

static atomic_int fword;
static atomic_int woke;

static void *bitset_waiter(void *arg) {
    (void)arg;
    long r = futex(&fword, FUTEX_WAIT_BITSET | FUTEX_PRIVATE_FLAG, 0, NULL, NULL, 0x2);
    atomic_store(&woke, r == 0 ? 1 : -1);
    return NULL;
}

static struct timespec ahead(clockid_t c, long ms) {
    struct timespec t;
    clock_gettime(c, &t);
    t.tv_nsec += ms * 1000000;
    while (t.tv_nsec >= 1000000000) {
        t.tv_sec++;
        t.tv_nsec -= 1000000000;
    }
    return t;
}

static _Atomic int qa, qb;

static void *requeue_waiter(void *arg) {
    struct timespec rel = { 3, 0 };
    long a = now_ms();
    long r = futex(&qa, FUTEX_WAIT | FUTEX_PRIVATE_FLAG, 0, &rel, NULL, 0);
    *(long *)arg = r == 0 ? now_ms() - a : -1;
    return NULL;
}

static void requeue_apart(void) {
    int up[2], down[2];
    if (pipe(up) != 0 || pipe(down) != 0) return;
    atomic_store(&qa, 0);
    pid_t pid = fork();
    if (pid == 0) {
        long took = -1;
        pthread_t t;
        pthread_create(&t, NULL, requeue_waiter, &took);
        sleep_ms(100);
        char c = 1;
        write(up[1], &c, 1);
        read(down[0], &c, 1);
        futex(&qa, FUTEX_WAKE | FUTEX_PRIVATE_FLAG, 1, NULL, NULL, 0);
        pthread_join(t, NULL);
        _exit(took >= 0 && took < 2000 ? 0 : 1);
    }
    char c;
    read(up[0], &c, 1);
    long moved = futex(&qa, FUTEX_CMP_REQUEUE | FUTEX_PRIVATE_FLAG, 0, (const struct timespec *)1, (int *)&qb, 0);
    write(down[1], &c, 1);
    int status = -1;
    waitpid(pid, &status, 0);
    check(moved == 0 && WIFEXITED(status) && WEXITSTATUS(status) == 0, "FUTEX_CMP_REQUEUE leaves another process's waiters at the same address alone, as musl's condition variables need when the same program runs twice (moved %ld, status %#x)", moved, status);
    for (int i = 0; i < 2; i++) close(up[i]), close(down[i]);
}

static void futexes(void) {
    requeue_apart();
    atomic_store(&fword, 0);
    struct timespec t = ahead(CLOCK_MONOTONIC, 50);
    long a = now_ms();
    errno = 0;
    long r = futex(&fword, FUTEX_WAIT_BITSET | FUTEX_PRIVATE_FLAG, 0, &t, NULL, FUTEX_BITSET_MATCH_ANY);
    long el = now_ms() - a;
    check(r < 0 && errno == ETIMEDOUT && el >= 45 && el < 1000, "FUTEX_WAIT_BITSET with an absolute MONOTONIC time times out on time (%ld ms)", el);
    t = ahead(CLOCK_REALTIME, 50);
    a = now_ms();
    errno = 0;
    r = futex(&fword, FUTEX_WAIT_BITSET | FUTEX_PRIVATE_FLAG | FUTEX_CLOCK_REALTIME, 0, &t, NULL, FUTEX_BITSET_MATCH_ANY);
    el = now_ms() - a;
    check(r < 0 && errno == ETIMEDOUT && el >= 45 && el < 1000, "FUTEX_WAIT_BITSET|FUTEX_CLOCK_REALTIME with an absolute time (%ld ms)", el);
    clock_gettime(CLOCK_MONOTONIC, &t);
    t.tv_sec -= 1;
    a = now_ms();
    errno = 0;
    r = futex(&fword, FUTEX_WAIT_BITSET | FUTEX_PRIVATE_FLAG, 0, &t, NULL, FUTEX_BITSET_MATCH_ANY);
    check(r < 0 && errno == ETIMEDOUT && now_ms() - a < 20, "an absolute time already past times out at once");
    struct timespec rel = { 0, 50000000 };
    a = now_ms();
    errno = 0;
    r = futex(&fword, FUTEX_WAIT | FUTEX_PRIVATE_FLAG, 0, &rel, NULL, 0);
    el = now_ms() - a;
    check(r < 0 && errno == ETIMEDOUT && el >= 45 && el < 1000, "FUTEX_WAIT with a relative 50 ms (%ld ms)", el);
    errno = 0;
    check(futex(&fword, FUTEX_WAIT_BITSET | FUTEX_PRIVATE_FLAG, 1, NULL, NULL, FUTEX_BITSET_MATCH_ANY) < 0 && errno == EAGAIN, "a changed value gives EAGAIN");
    errno = 0;
    check(futex(&fword, FUTEX_WAIT_BITSET | FUTEX_PRIVATE_FLAG, 0, NULL, NULL, 0) < 0 && errno == EINVAL, "bitset 0 gives EINVAL");
    pthread_t th;
    atomic_store(&woke, 0);
    pthread_create(&th, NULL, bitset_waiter, NULL);
    sleep_ms(30);
    long w1 = futex(&fword, FUTEX_WAKE_BITSET | FUTEX_PRIVATE_FLAG, 1, NULL, NULL, 0x1);
    sleep_ms(10);
    int still = atomic_load(&woke) == 0;
    long w2 = futex(&fword, FUTEX_WAKE_BITSET | FUTEX_PRIVATE_FLAG, 1, NULL, NULL, 0x2);
    pthread_join(th, NULL);
    check(w1 == 0 && still && w2 == 1 && atomic_load(&woke) == 1, "FUTEX_WAKE_BITSET wakes only waiters whose bits match (%ld then %ld)", w1, w2);

    pthread_mutex_t m = PTHREAD_MUTEX_INITIALIZER;
    pthread_cond_t c;
    pthread_condattr_t ca;
    pthread_condattr_init(&ca);
    pthread_condattr_setclock(&ca, CLOCK_MONOTONIC);
    pthread_cond_init(&c, &ca);
    pthread_mutex_lock(&m);
    t = ahead(CLOCK_MONOTONIC, 40);
    a = now_ms();
    int e = pthread_cond_timedwait(&c, &m, &t);
    el = now_ms() - a;
    pthread_mutex_unlock(&m);
    check(e == ETIMEDOUT && el >= 35 && el < 1000, "pthread_cond_timedwait on a MONOTONIC condvar (%ld ms)", el);
}

static void scheduling(void) {
    struct sched_param p = { 0 };
    check(syscall(SYS_sched_getscheduler, 0) == SCHED_OTHER, "sched_getscheduler system call is SCHED_OTHER (musl's wrapper always says ENOSYS)");
    check(syscall(SYS_sched_setscheduler, 0, SCHED_OTHER, &p) == 0, "sched_setscheduler SCHED_OTHER");
    errno = 0;
    long r = syscall(SYS_sched_setscheduler, 0, SCHED_IDLE, &p);
    check(r == 0 || errno == EINVAL || errno == EPERM, "sched_setscheduler SCHED_IDLE works or fails cleanly (errno %d)", r ? errno : 0);
    syscall(SYS_sched_setscheduler, 0, SCHED_OTHER, &p);
    p.sched_priority = 10;
    errno = 0;
    r = syscall(SYS_sched_setscheduler, 0, SCHED_RR, &p);
    check(r == 0 || errno == EPERM, "sched_setscheduler SCHED_RR works or gives EPERM (errno %d)", r ? errno : 0);
    p.sched_priority = 0;
    syscall(SYS_sched_setscheduler, 0, SCHED_OTHER, &p);
    struct {
        uint32_t size, policy;
        uint64_t flags;
        int32_t nice;
        uint32_t priority;
        uint64_t runtime, deadline, period;
        uint32_t util_min, util_max;
    } at = { sizeof at, SCHED_BATCH, 0x01 | 0x20, 5, 0, 0, 0, 0, 205, 0 };
    errno = 0;
    r = syscall(SYS_sched_setattr, tid(), &at, 0);
    check(r == 0 || errno == EOPNOTSUPP, "sched_setattr with a utilisation clamp, as WebKit asks first (errno %d)", r ? errno : 0);
    at.flags = 0x01;
    at.util_min = 0;
    check(syscall(SYS_sched_setattr, tid(), &at, 0) == 0, "sched_setattr SCHED_BATCH nice 5, as WebKit's utility threads ask");
    memset(&at, 0, sizeof at);
    check(syscall(SYS_sched_getattr, 0, &at, sizeof at, 0) == 0 && at.policy == SCHED_BATCH && at.nice == 5, "sched_getattr reads back SCHED_BATCH nice %d", at.nice);
    memset(&at, 0, sizeof at);
    at.size = sizeof at;
    at.policy = SCHED_OTHER;
    at.nice = 0;
    errno = 0;
    r = syscall(SYS_sched_setattr, 0, &at, 0);
    check(r == 0 || errno == EPERM, "sched_setattr back to nice 0 works or needs privilege (errno %d)", r ? errno : 0);
    check(sched_get_priority_max(SCHED_RR) == 99 && sched_get_priority_min(SCHED_RR) == 1, "SCHED_RR priorities 1 to 99");
    check(pthread_setschedparam(pthread_self(), SCHED_OTHER, &p) == 0, "pthread_setschedparam SCHED_OTHER");
    errno = 0;
    check(setpriority(PRIO_PROCESS, 0, 5) == 0 && getpriority(PRIO_PROCESS, 0) == 5, "setpriority 5 and getpriority reads it back (%d)", getpriority(PRIO_PROCESS, 0));
    pid_t me = tid();
    check(setpriority(PRIO_PROCESS, me, 6) == 0 && getpriority(PRIO_PROCESS, me) == 6, "setpriority on this thread's id (%d)", getpriority(PRIO_PROCESS, me));
    setpriority(PRIO_PROCESS, 0, 0);
    cpu_set_t set;
    CPU_ZERO(&set);
    check(sched_getaffinity(0, sizeof set, &set) == 0 && CPU_COUNT(&set) >= 1, "sched_getaffinity lists %d cores", CPU_COUNT(&set));
    long on = sysconf(_SC_NPROCESSORS_ONLN), conf = sysconf(_SC_NPROCESSORS_CONF);
    check(on == CPU_COUNT(&set) && conf >= on, "sysconf NPROCESSORS_ONLN %ld, NPROCESSORS_CONF %ld", on, conf);
    long pages = sysconf(_SC_PHYS_PAGES), avail = sysconf(_SC_AVPHYS_PAGES), psz = sysconf(_SC_PAGESIZE);
    check(psz == 4096 && pages * psz >= (100l << 20) && avail > 0 && avail <= pages, "sysconf PHYS_PAGES %ld (%ld MiB), AVPHYS_PAGES %ld, PAGESIZE %ld", pages, pages * psz >> 20, avail, psz);
    check(sysconf(_SC_CLK_TCK) == 100, "sysconf CLK_TCK is 100");
    struct sysinfo si;
    check(sysinfo(&si) == 0 && si.totalram > 0 && si.mem_unit > 0 && si.procs > 0, "sysinfo");
}

static int clean_failure(int e) {
    return e == ENOENT || e == EACCES || e == EPERM || e == ENOTDIR || e == ENODEV || e == EINVAL || e == EOPNOTSUPP;
}

static void procfs(void) {
    static char buf[1 << 16];
    long size = 0, rss = 0, shared = 0;
    check(read_file("/proc/self/statm", buf, sizeof buf) > 0 && sscanf(buf, "%ld %ld %ld", &size, &rss, &shared) == 3 && rss > 0 && size >= rss, "/proc/self/statm has size %ld, resident %ld pages", size, rss);
    int n = read_file("/proc/self/status", buf, sizeof buf);
    char *vm = n > 0 ? strstr(buf, "VmRSS:") : NULL;
    char *th = n > 0 ? strstr(buf, "Threads:") : NULL;
    check(vm && th && strstr(buf, "Name:") && strstr(buf, "Pid:") && strstr(buf, "VmSize:"), "/proc/self/status has Name, Pid, VmSize, VmRSS and Threads");
    n = read_file("/proc/self/maps", buf, sizeof buf);
    unsigned long lo, hi;
    char perms[8];
    check(n > 0 && sscanf(buf, "%lx-%lx %7s", &lo, &hi, perms) == 3 && hi > lo, "/proc/self/maps lines parse as start-end perms");
    check(n > 0 && strstr(buf, "[stack]") != NULL, "/proc/self/maps names the [stack]");
    n = read_file("/proc/meminfo", buf, sizeof buf);
    long total = 0, avail = 0;
    char *mt = n > 0 ? strstr(buf, "MemTotal:") : NULL, *ma = n > 0 ? strstr(buf, "MemAvailable:") : NULL;
    if (mt) sscanf(mt, "MemTotal: %ld", &total);
    if (ma) sscanf(ma, "MemAvailable: %ld", &avail);
    check(total > 0 && avail > 0 && avail <= total, "/proc/meminfo has MemTotal %ld kB and MemAvailable %ld kB", total, avail);
    n = read_file("/proc/self/stat", buf, sizeof buf);
    char *close_paren = n > 0 ? strrchr(buf, ')') : NULL;
    int fields = 0;
    unsigned long utime = 0;
    if (close_paren) {
        char state;
        int ppid;
        fields = sscanf(close_paren + 2, "%c %d %*d %*d %*d %*d %*u %*u %*u %*u %*u %lu", &state, &ppid, &utime);
    }
    check(fields == 3, "/proc/self/stat parses through utime");
    const char *absent[] = { "/sys/class/dmi/id/chassis_type", "/sys/firmware/acpi/pm_profile" };
    for (size_t i = 0; i < sizeof absent / sizeof absent[0]; i++) {
        errno = 0;
        int fd = open(absent[i], O_RDONLY | O_CLOEXEC);
        check(fd < 0 && errno == ENOENT, "%s is ENOENT, as GLib expects on a board without DMI or ACPI (errno %d)", absent[i], errno);
        if (fd >= 0) close(fd);
    }
    const char *maybe[] = {
        "/proc/self/cgroup", "/sys/fs/cgroup/memory.max", "/sys/fs/cgroup/memory.current", "/sys/fs/cgroup/cgroup.controllers",
        "/sys/fs/cgroup/memory/memory.limit_in_bytes", "/proc/self/smaps_rollup", "/proc/self/smaps", "/proc/self/oom_score_adj",
        "/proc/self/mountinfo", "/proc/mounts", "/proc/stat", "/proc/cpuinfo", "/proc/sys/kernel/random/boot_id",
        "/sys/devices/system/cpu/online", "/proc/self/task", "/proc/self/io", "/proc/pressure/memory", "/proc/sys/vm/overcommit_memory",
    };
    for (size_t i = 0; i < sizeof maybe / sizeof maybe[0]; i++) {
        errno = 0;
        int fd = open(maybe[i], O_RDONLY | O_CLOEXEC);
        if (fd < 0) {
            int e = errno;
            check(clean_failure(e), "%s is missing and says so cleanly", maybe[i]);
            if (clean_failure(e)) note("%s: not there (errno %d)", maybe[i], e);
            continue;
        }
        struct stat st;
        fstat(fd, &st);
        if (S_ISDIR(st.st_mode)) {
            close(fd);
            check(1, "%s is a folder", maybe[i]);
            continue;
        }
        ssize_t k = read(fd, buf, sizeof buf - 1);
        int e = errno;
        close(fd);
        errno = e;
        check(k >= 0 || clean_failure(e), "%s opens and reads (%zd bytes)", maybe[i], k);
        if (k > 0) {
            buf[k] = 0;
            char *nl = strchr(buf, '\n');
            if (nl) *nl = 0;
            note("%s: %.70s", maybe[i], buf);
        }
    }
    int fd = open("/proc/self/oom_score_adj", O_WRONLY | O_CLOEXEC);
    if (fd >= 0) {
        errno = 0;
        ssize_t k = write(fd, "100", 3);
        check(k == 3 || clean_failure(errno), "writing /proc/self/oom_score_adj works or fails cleanly");
        close(fd);
    }
}

static void netlink(void) {
    int fd = socket(AF_NETLINK, SOCK_RAW | SOCK_CLOEXEC, NETLINK_ROUTE);
    if (fd < 0) {
        check(errno == EAFNOSUPPORT || errno == EPROTONOSUPPORT, "AF_NETLINK is refused cleanly (errno %d)", errno);
        return;
    }
    struct sockaddr_nl a = { .nl_family = AF_NETLINK, .nl_groups = RTMGRP_IPV4_ROUTE | RTMGRP_IPV6_ROUTE };
    if (bind(fd, (struct sockaddr *)&a, sizeof a) != 0) {
        check(clean_failure(errno) || errno == EADDRNOTAVAIL, "AF_NETLINK bind to route groups fails cleanly (errno %d)", errno);
        close(fd);
        return;
    }
    int on = 1;
    int cred = setsockopt(fd, SOL_SOCKET, SO_PASSCRED, &on, sizeof on);
    struct {
        struct nlmsghdr h;
        struct rtgenmsg g;
    } req = { { sizeof req, RTM_GETROUTE, NLM_F_REQUEST | NLM_F_DUMP, 1, 0 }, { AF_UNSPEC } };
    struct sockaddr_nl kernel = { .nl_family = AF_NETLINK };
    ssize_t s = sendto(fd, &req, sizeof req, 0, (struct sockaddr *)&kernel, sizeof kernel);
    if (s != (ssize_t)sizeof req) {
        check(s < 0 && clean_failure(errno), "an RTM_GETROUTE dump request fails cleanly (errno %d)", errno);
        close(fd);
        return;
    }
    int done = 0, routes = 0, creds_ok = 1, rounds = 0;
    static char buf[1 << 16];
    while (!done && rounds++ < 50) {
        struct pollfd pf = { fd, POLLIN, 0 };
        if (poll(&pf, 1, 2000) != 1) break;
        char cbuf[CMSG_SPACE(sizeof(struct ucred))];
        struct iovec io = { buf, sizeof buf };
        struct msghdr m = { .msg_iov = &io, .msg_iovlen = 1, .msg_control = cbuf, .msg_controllen = sizeof cbuf };
        ssize_t n = recvmsg(fd, &m, 0);
        if (n <= 0) break;
        struct cmsghdr *c = CMSG_FIRSTHDR(&m);
        if (cred == 0) {
            struct ucred u = { .pid = -1 };
            if (c && c->cmsg_type == SCM_CREDENTIALS) memcpy(&u, CMSG_DATA(c), sizeof u);
            if (u.pid != 0) creds_ok = 0;
        }
        for (struct nlmsghdr *h = (struct nlmsghdr *)buf; NLMSG_OK(h, (size_t)n); h = NLMSG_NEXT(h, n)) {
            if (h->nlmsg_type == NLMSG_DONE) done = 1;
            else if (h->nlmsg_type == RTM_NEWROUTE) routes++;
            else if (h->nlmsg_type == NLMSG_ERROR) done = -1;
        }
    }
    check(done == 1, "AF_NETLINK works: the route dump ends with NLMSG_DONE after %d routes (state %d), as glib's network monitor needs", routes, done);
    check(cred != 0 || creds_ok, "netlink replies carry SCM_CREDENTIALS from pid 0, or glib ignores them and waits forever");
    close(fd);
}

static int inotify_has(int fd, uint32_t mask, const char *name, int ms) {
    static char buf[8192];
    long end = now_ms() + ms;
    while (now_ms() < end) {
        struct pollfd pf = { fd, POLLIN, 0 };
        if (poll(&pf, 1, 50) != 1) continue;
        ssize_t n = read(fd, buf, sizeof buf);
        for (char *p = buf; n > 0 && p < buf + n;) {
            struct inotify_event *e = (struct inotify_event *)p;
            if ((e->mask & mask) && (!name || (e->len && strcmp(e->name, name) == 0))) return 1;
            p += sizeof *e + e->len;
        }
    }
    return 0;
}

static void inotify(void) {
    const char *dir = "/tmp/wk-inotify";
    mkdir(dir, 0755);
    int fd = inotify_init1(IN_NONBLOCK | IN_CLOEXEC);
    check(fd >= 0 && cloexec(fd), "inotify_init1(IN_NONBLOCK|IN_CLOEXEC)");
    if (fd < 0) return;
    int wd = inotify_add_watch(fd, dir, IN_CREATE | IN_DELETE | IN_MODIFY | IN_MOVED_FROM | IN_MOVED_TO | IN_CLOSE_WRITE | IN_ATTRIB | IN_DELETE_SELF);
    check(wd >= 0, "watch %s", dir);
    char path[128], path2[128];
    snprintf(path, sizeof path, "%s/file", dir);
    snprintf(path2, sizeof path2, "%s/renamed", dir);
    unlink(path);
    unlink(path2);
    int f = open(path, O_WRONLY | O_CREAT | O_TRUNC, 0644);
    check(inotify_has(fd, IN_CREATE, "file", 1000), "IN_CREATE for a new file");
    write(f, "x", 1);
    check(inotify_has(fd, IN_MODIFY, "file", 1000), "IN_MODIFY for a write");
    close(f);
    check(inotify_has(fd, IN_CLOSE_WRITE, "file", 1000), "IN_CLOSE_WRITE on close");
    chmod(path, 0600);
    check(inotify_has(fd, IN_ATTRIB, "file", 1000), "IN_ATTRIB for chmod");
    rename(path, path2);
    check(inotify_has(fd, IN_MOVED_FROM | IN_MOVED_TO, NULL, 1000), "IN_MOVED_FROM/IN_MOVED_TO for a rename");
    int fw = inotify_add_watch(fd, path2, IN_MODIFY | IN_DELETE_SELF);
    check(fw >= 0, "watch a single file");
    unlink(path2);
    check(inotify_has(fd, IN_DELETE | IN_DELETE_SELF, NULL, 1000), "IN_DELETE for the unlink");
    check(inotify_rm_watch(fd, wd) == 0, "inotify_rm_watch");
    check(inotify_has(fd, IN_IGNORED, NULL, 1000), "IN_IGNORED after removing the watch");
    errno = 0;
    check(inotify_add_watch(fd, "/no/such/place", IN_CREATE) < 0 && errno == ENOENT, "watching a missing path gives ENOENT");
    close(fd);
    rmdir(dir);
}

static pthread_barrier_t gather;
static atomic_int alive;

static void *crowd(void *arg) {
    (void)arg;
    atomic_fetch_add(&alive, 1);
    pthread_barrier_wait(&gather);
    volatile int x = 0;
    for (int i = 0; i < 10000; i++) x += i;
    pthread_barrier_wait(&gather);
    return NULL;
}

static void many_threads(void) {
    pthread_t t[THREADS];
    pthread_attr_t a;
    pthread_attr_init(&a);
    pthread_attr_setstacksize(&a, 256 * 1024);
    pthread_barrier_init(&gather, NULL, THREADS + 1);
    atomic_store(&alive, 0);
    int made = 0;
    long t0 = now_ms();
    for (int i = 0; i < THREADS; i++) {
        if (pthread_create(&t[i], &a, crowd, NULL) != 0) break;
        made++;
    }
    check(made == THREADS, "create %d threads (%d made, %ld ms)", THREADS, made, now_ms() - t0);
    if (made != THREADS) {
        note("stopping the thread test early; the rest would block on the barrier");
        _exit(failures);
    }
    pthread_barrier_wait(&gather);
    char buf[4096];
    int count = 0;
    if (read_file("/proc/self/status", buf, sizeof buf) > 0 && strstr(buf, "Threads:")) sscanf(strstr(buf, "Threads:"), "Threads: %d", &count);
    check(count == THREADS + 1, "/proc/self/status says Threads: %d", count);
    DIR *d = opendir("/proc/self/task");
    int tasks = 0;
    if (d) {
        struct dirent *e;
        while ((e = readdir(d)))
            if (e->d_name[0] != '.') tasks++;
        closedir(d);
    }
    check(tasks == THREADS + 1, "/proc/self/task lists %d threads", tasks);
    pthread_barrier_wait(&gather);
    for (int i = 0; i < made; i++) pthread_join(t[i], NULL);
    check(atomic_load(&alive) == THREADS, "all %d ran and were joined (%ld ms)", THREADS, now_ms() - t0);
}

struct tls_probe {
    long (*bump)(void);
    char *(*addr)(void);
    long first;
    char *where;
    char init;
};

static void *tls_thread(void *arg) {
    struct tls_probe *p = arg;
    p->first = p->bump();
    p->where = p->addr();
    p->init = p->where[0];
    return NULL;
}

static atomic_int early_go;

static void *early(void *arg) {
    struct tls_probe *p = arg;
    while (!atomic_load(&early_go)) sleep_ms(1);
    return tls_thread(p);
}

static void big_library(void) {
    struct tls_probe pre = {0};
    pthread_t te;
    atomic_store(&early_go, 0);
    pthread_create(&te, NULL, early, &pre);
    long before = free_kib(), rss0 = rss_kib();
    long t0 = now_ms();
    void *h = dlopen("libwkbig.so", RTLD_NOW | RTLD_LOCAL);
    long el = now_ms() - t0;
    check(h != NULL, "dlopen a 68 MiB library with TLS (%s, %ld ms)", h ? "loaded" : dlerror(), el);
    if (!h) {
        atomic_store(&early_go, 1);
        pthread_join(te, NULL);
        return;
    }
    long cost = before - free_kib(), rss = rss_kib() - rss0;
    note("loading it took %ld ms, used %ld KiB of memory and added %ld KiB resident", el, cost, rss);
    check(cost < 24 * 1024, "the library's 68 MiB are mapped on demand, not copied in (%ld KiB used)", cost);
    long (*far)(void) = (long (*)(void))dlsym(h, "wk_far");
    long (*sum)(size_t) = (long (*)(size_t))dlsym(h, "wk_blob_sum");
    pre.bump = (long (*)(void))dlsym(h, "wk_tls_bump");
    pre.addr = (char *(*)(void))dlsym(h, "wk_tls_addr");
    check(far && sum && pre.bump && pre.addr, "dlsym finds the functions");
    if (!far || !sum || !pre.bump || !pre.addr) return;
    check(far() == 77, "a function 8 MiB into its code runs");
    t0 = now_ms();
    long s = sum(4096);
    check(s == (long)(BLOB / 4096) * 0x5a + 0x7e, "every page of the 60 MiB of read-only data reads right (%ld ms)", now_ms() - t0);
    struct tls_probe main_probe = pre;
    tls_thread(&main_probe);
    check(main_probe.first == 6 && main_probe.init == 1, "this thread's copy of the library's TLS starts from its initial values");
    struct tls_probe ps[3];
    pthread_t ts[3];
    for (int i = 0; i < 3; i++) {
        ps[i] = pre;
        pthread_create(&ts[i], NULL, tls_thread, &ps[i]);
    }
    for (int i = 0; i < 3; i++) pthread_join(ts[i], NULL);
    int distinct = ps[0].where != ps[1].where && ps[1].where != ps[2].where && ps[0].where != main_probe.where;
    check(distinct && ps[0].first == 6 && ps[1].first == 6 && ps[2].first == 6 && ps[0].init == 1, "three new threads each get their own initialised TLS block");
    atomic_store(&early_go, 1);
    pthread_join(te, NULL);
    check(pre.first == 6 && pre.init == 1 && pre.where != main_probe.where, "a thread started before dlopen also gets the library's TLS");
    check(dlclose(h) == 0, "dlclose");

    pid_t pid = fork();
    if (pid == 0) {
        void *h2 = dlopen("libwkbig.so", RTLD_NOW);
        _exit(h2 && ((long (*)(void))dlsym(h2, "wk_far"))() == 77 ? 0 : 1);
    }
    int st = -1;
    waitpid(pid, &st, 0);
    check(WIFEXITED(st) && WEXITSTATUS(st) == 0, "a forked child dlopens it too");
}

static void io_uring(void) {
    unsigned char params[120] = {0};
    errno = 0;
    long r = syscall(SYS_io_uring_setup, 4, params);
    check(r == -1 && errno == ENOSYS, "io_uring_setup says ENOSYS, so libuv falls back to epoll (errno %d)", errno);
}

void test_misc(void) {
    randomness();
    io_uring();
    clocks();
    futexes();
    scheduling();
    procfs();
    netlink();
    inotify();
    many_threads();
    big_library();
}
