#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <mqueue.h>
#include <poll.h>
#include <pthread.h>
#include <sched.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/personality.h>
#include <sys/reboot.h>
#include <sys/select.h>
#include <sys/stat.h>
#include <sys/statfs.h>
#include <sys/syscall.h>
#include <sys/time.h>
#include <sys/timex.h>
#include <sys/utsname.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define CAP_V1 0x19980330
#define CAP_V3 0x20080522
#define CAP_SYS_TIME 25

struct cap_head {
    uint32_t version;
    int pid;
};

struct cap_data {
    uint32_t effective, permitted, inheritable;
};

static int bad;

/* Which call of a chained check was attempted last. `&&` short-circuits, so the term that
   fails is the one whose name is left in `step`, and a BAD line over four system calls can
   say which of the four it died on instead of printing an errno an earlier step left
   behind. */
static const char *step;

static const char *step_at(const char *name)
{
    step = name;
    return name;
}

#define STEP(name, expr) (step_at(name), (expr))

static void check(int ok, const char *what)
{
    printf("%s %s\n", ok ? "ok" : "BAD", what);
    if (!ok)
        printf("    errno %d (%s)%s%s\n", errno, strerror(errno),
               step ? " at " : "", step ? step : "");
    bad += !ok;
    step = 0;
}

static int fails(long r, int e)
{
    return r == -1 && errno == e;
}

static long ms_since(const struct timespec *a)
{
    struct timespec b;
    clock_gettime(CLOCK_MONOTONIC, &b);
    return (b.tv_sec - a->tv_sec) * 1000 + (b.tv_nsec - a->tv_nsec) / 1000000;
}

static int put(const char *path, const char *text)
{
    int fd = open(path, O_CREAT | O_TRUNC | O_WRONLY, 0644);
    if (fd < 0)
        return -1;
    int n = write(fd, text, strlen(text));
    return close(fd) == 0 && n == (int)strlen(text) ? 0 : -1;
}

static int has(const char *path, const char *text)
{
    char buf[256] = {0};
    int fd = open(path, O_RDONLY);
    if (fd < 0)
        return 0;
    int n = read(fd, buf, sizeof buf - 1);
    close(fd);
    return n > 0 && strstr(buf, text) != NULL;
}

static int mounted(const char *point, const char *type)
{
    char buf[8192] = {0}, want[256];
    int fd = open("/proc/mounts", O_RDONLY), n = 0, r;
    if (fd < 0)
        return 0;
    while (n < (int)sizeof buf - 1 && (r = read(fd, buf + n, sizeof buf - 1 - n)) > 0)
        n += r;
    close(fd);
    snprintf(want, sizeof want, " %s %s ", point, type);
    return strstr(buf, want) != NULL;
}

static void names(void)
{
    struct utsname u;
    char host[80];
    check(sethostname("testhost", 8) == 0, "sethostname");
    check(uname(&u) == 0 && strcmp(u.nodename, "testhost") == 0, "uname shows the new host name");
    check(gethostname(host, sizeof host) == 0 && strcmp(host, "testhost") == 0, "gethostname");
    check(has("/etc/hostname", "testhost"), "/etc/hostname follows");
    check(sethostname("x", 65) == -1 && errno == EINVAL, "sethostname refuses 65 bytes");
    check(sethostname((const char *)8, 4) == -1 && errno == EFAULT, "sethostname with a bad pointer");
    check(setdomainname("example.org", 11) == 0 && uname(&u) == 0 && strcmp(u.domainname, "example.org") == 0, "setdomainname");
    errno = 0;
    check(STEP("setdomainname(\"\", 0)", setdomainname("", 0) == 0)
          && STEP("sethostname(\"bramble\", 7)", sethostname("bramble", 7) == 0)
          && STEP("uname", uname(&u) == 0)
          && STEP("the nodename reads back", strcmp(u.nodename, "bramble") == 0), "names restored");
}

static void times(void)
{
    struct timespec t0, t, bad_ts = {1, 2000000000};
    struct timeval tv;
    struct timezone tz = {1000, 0};
    struct timex tx;
    clock_gettime(CLOCK_REALTIME, &t0);
    t = t0;
    t.tv_sec += 3600;
    check(clock_settime(CLOCK_REALTIME, &t) == 0, "clock_settime");
    clock_gettime(CLOCK_REALTIME, &t);
    check(t.tv_sec >= t0.tv_sec + 3600 && t.tv_sec <= t0.tv_sec + 3602, "the clock moved an hour");
    check(fails(clock_settime(CLOCK_MONOTONIC, &t), EINVAL), "clock_settime refuses the monotonic clock");
    check(fails(clock_settime(CLOCK_REALTIME, &bad_ts), EINVAL), "clock_settime refuses 2e9 ns");
    check(fails(clock_settime(CLOCK_REALTIME, (void *)8), EFAULT), "clock_settime with a bad pointer");
    tv.tv_sec = t0.tv_sec + 7200;
    tv.tv_usec = 500000;
    check(syscall(SYS_settimeofday, &tv, NULL) == 0, "settimeofday");
    gettimeofday(&tv, NULL);
    check(tv.tv_sec >= t0.tv_sec + 7200 && tv.tv_sec <= t0.tv_sec + 7202, "the clock moved two hours");
    check(fails(syscall(SYS_settimeofday, NULL, &tz), EINVAL), "settimeofday refuses a 1000 minute time zone");
    tv.tv_usec = 1000001;
    check(fails(syscall(SYS_settimeofday, &tv, NULL), EINVAL), "settimeofday refuses 1000001 us");
    memset(&tx, 0, sizeof tx);
    int state = adjtimex(&tx);
    check(STEP("the return state", state == TIME_ERROR) && STEP("STA_UNSYNC", (tx.status & STA_UNSYNC))
          && STEP("tick", tx.tick == 10000) && STEP("precision", tx.precision == 1),
          "adjtimex reads an unsynchronised clock");
    memset(&tx, 0, sizeof tx);
    tx.modes = ADJ_STATUS;
    tx.status = STA_PLL;
    check(adjtimex(&tx) == TIME_OK && (tx.status & STA_PLL), "adjtimex sets the status");
    memset(&tx, 0, sizeof tx);
    tx.modes = ADJ_FREQUENCY | ADJ_MAXERROR;
    tx.freq = 65536 * 10;
    tx.maxerror = 1234;
    check(adjtimex(&tx) == TIME_OK && tx.freq == 65536 * 10 && tx.maxerror == 1234, "adjtimex sets frequency and maximum error");
    clock_gettime(CLOCK_REALTIME, &t0);
    memset(&tx, 0, sizeof tx);
    tx.modes = ADJ_SETOFFSET;
    tx.time.tv_sec = 10;
    check(adjtimex(&tx) >= 0, "adjtimex ADJ_SETOFFSET");
    clock_gettime(CLOCK_REALTIME, &t);
    check(t.tv_sec >= t0.tv_sec + 10 && t.tv_sec <= t0.tv_sec + 11, "ADJ_SETOFFSET moved the clock ten seconds");
    memset(&tx, 0, sizeof tx);
    tx.modes = ADJ_TICK;
    tx.tick = 50000;
    check(fails(adjtimex(&tx), EINVAL), "adjtimex refuses a tick 5 times too long");
    memset(&tx, 0, sizeof tx);
    check(fails(clock_adjtime(CLOCK_MONOTONIC, &tx), EOPNOTSUPP), "clock_adjtime on the monotonic clock");
    check(fails(clock_adjtime(99, &tx), EINVAL), "clock_adjtime on an unknown clock");
    check(fails(adjtimex((void *)8), EFAULT), "adjtimex with a bad pointer");
    memset(&tx, 0, sizeof tx);
    tx.modes = ADJ_STATUS | ADJ_FREQUENCY;
    tx.status = STA_UNSYNC;
    check(adjtimex(&tx) == TIME_ERROR, "status back to unsynchronised");
    clock_gettime(CLOCK_REALTIME, &t);
    t.tv_sec -= 7210;
    clock_settime(CLOCK_REALTIME, &t);
}

static void *sleeper(void *arg)
{
    (void)arg;
    struct timespec pause = {0, 300000000};
    nanosleep(&pause, NULL);
    return NULL;
}

static void sched(void)
{
    struct sched_param p = {0};
    struct timespec ts;
    check(sched_get_priority_max(SCHED_FIFO) == 99 && sched_get_priority_min(SCHED_FIFO) == 1, "FIFO priorities 1 to 99");
    check(sched_get_priority_max(SCHED_RR) == 99 && sched_get_priority_min(SCHED_OTHER) == 0 && sched_get_priority_max(SCHED_IDLE) == 0, "other priority ranges");
    check(fails(sched_get_priority_max(42), EINVAL), "an unknown policy has no priorities");
    check(syscall(SYS_sched_getscheduler, 0) == SCHED_OTHER, "starts as SCHED_OTHER");
    p.sched_priority = 10;
    check(syscall(SYS_sched_setscheduler, 0, SCHED_FIFO, &p) == 0 && syscall(SYS_sched_getscheduler, 0) == SCHED_FIFO, "SCHED_FIFO");
    p.sched_priority = 0;
    check(syscall(SYS_sched_getparam, 0, &p) == 0 && p.sched_priority == 10, "sched_getparam");
    check(syscall(SYS_sched_rr_get_interval, 0, &ts) == 0 && ts.tv_sec == 0 && ts.tv_nsec == 0, "FIFO has no time slice");
    p.sched_priority = 5;
    check(syscall(SYS_sched_setscheduler, getpid(), SCHED_RR, &p) == 0 && syscall(SYS_sched_rr_get_interval, 0, &ts) == 0 && ts.tv_nsec == 100000000, "SCHED_RR with a 100 ms slice");
    p.sched_priority = 20;
    check(syscall(SYS_sched_setparam, 0, &p) == 0 && syscall(SYS_sched_getparam, 0, &p) == 0 && p.sched_priority == 20, "sched_setparam");
    p.sched_priority = 0;
    check(fails(syscall(SYS_sched_setscheduler, 0, SCHED_FIFO, &p), EINVAL), "FIFO refuses priority 0");
    p.sched_priority = 5;
    check(fails(syscall(SYS_sched_setscheduler, 0, SCHED_OTHER, &p), EINVAL), "OTHER refuses priority 5");
    check(fails(syscall(SYS_sched_setscheduler, 0, 42, &p), EINVAL), "unknown policy refused");
    check(fails(syscall(SYS_sched_setscheduler, 0, SCHED_OTHER, NULL), EINVAL), "a null parameter refused");
    check(fails(syscall(SYS_sched_getscheduler, -1), EINVAL), "negative pid refused");
    check(fails(syscall(SYS_sched_getscheduler, 999999), ESRCH), "missing pid");
    p.sched_priority = 0;
    check(syscall(SYS_sched_setscheduler, 0, SCHED_BATCH, &p) == 0 && syscall(SYS_sched_getscheduler, 0) == SCHED_BATCH, "SCHED_BATCH");
    check(syscall(SYS_sched_setscheduler, 0, SCHED_IDLE, &p) == 0 && syscall(SYS_sched_getscheduler, 0) == SCHED_IDLE, "SCHED_IDLE");
    check(syscall(SYS_sched_setscheduler, 0, SCHED_OTHER | SCHED_RESET_ON_FORK, &p) == 0 &&
              syscall(SYS_sched_getscheduler, 0) == (SCHED_OTHER | SCHED_RESET_ON_FORK),
          "SCHED_RESET_ON_FORK is reported");
    pid_t child = fork();
    if (child == 0)
        _exit(syscall(SYS_sched_getscheduler, 0) == SCHED_OTHER ? 0 : 1);
    int status = -1;
    waitpid(child, &status, 0);
    check(WIFEXITED(status) && WEXITSTATUS(status) == 0, "a forked child drops SCHED_RESET_ON_FORK");
    syscall(SYS_sched_setscheduler, 0, SCHED_OTHER, &p);
    pthread_t th;
    int policy = -1;
    pthread_create(&th, NULL, sleeper, NULL);
    p.sched_priority = 7;
    check(pthread_setschedparam(th, SCHED_RR, &p) == 0, "pthread_setschedparam on another thread");
    p.sched_priority = 0;
    check(pthread_getschedparam(th, &policy, &p) == 0 && policy == SCHED_RR && p.sched_priority == 7, "pthread_getschedparam sees it");
    check(syscall(SYS_sched_getscheduler, 0) == SCHED_OTHER, "the calling thread kept SCHED_OTHER");
    pthread_join(th, NULL);
    unsigned cpu = 99, node = 99;
    check(syscall(SYS_getcpu, &cpu, &node, NULL) == 0 && cpu < 64 && node == 0, "getcpu");
    check(syscall(SYS_getcpu, NULL, NULL, NULL) == 0 && sched_getcpu() >= 0, "getcpu with no results");
    check(fails(syscall(SYS_getcpu, (void *)8, NULL, NULL), EFAULT), "getcpu with a bad pointer");
}

static void memory(void)
{
    char *page = mmap(NULL, 1 << 16, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    check(mlock(page, 4096) == 0 && munlock(page, 4096) == 0, "mlock and munlock");
    check(mlock(page + 100, 5000) == 0 && munlock(page, 1 << 16) == 0, "mlock rounds to pages");
    check(mlock(page, 0) == 0, "mlock of nothing");
    munmap(page + 32768, 32768);
    check(fails(mlock(page, 1 << 16), ENOMEM), "mlock over an unmapped page");
    check(fails(syscall(SYS_mlock2, page, 4096, 2), EINVAL), "mlock2 refuses unknown flags");
    check(syscall(SYS_mlock2, page, 4096, 1) == 0, "mlock2 MLOCK_ONFAULT");
    check(mlockall(MCL_CURRENT | MCL_FUTURE) == 0 && munlockall() == 0, "mlockall and munlockall");
    check(fails(mlockall(0), EINVAL) && fails(mlockall(MCL_ONFAULT), EINVAL) && fails(mlockall(64), EINVAL), "mlockall refuses bad flags");
    munmap(page, 32768);
    check(personality(0xffffffff) == PER_LINUX, "personality is PER_LINUX");
    check(personality(PER_LINUX | ADDR_NO_RANDOMIZE) == PER_LINUX && personality(0xffffffff) == (PER_LINUX | ADDR_NO_RANDOMIZE), "personality flags are kept");
    check(personality(PER_LINUX) == (PER_LINUX | ADDR_NO_RANDOMIZE), "personality restored");
    check(fails(syscall(SYS_restart_syscall), EINTR), "restart_syscall with nothing to restart");
}

static void caps(void)
{
    struct cap_head h = {CAP_V3, 0};
    struct cap_data d[2];
    struct timespec t;
    memset(d, 0, sizeof d);
    errno = 0;
    check(STEP("capget", syscall(SYS_capget, &h, d) == 0)
          && STEP("effective set 0", d[0].effective == 0xffffffff)
          && STEP("effective set 1", d[1].effective == 0x1ff)
          && STEP("permitted set 0", d[0].permitted == 0xffffffff), "root has every capability");
    h.version = 1;
    check(syscall(SYS_capget, &h, NULL) == 0 && h.version == CAP_V3, "capget with no data names the preferred version");
    h.version = 1;
    check(fails(syscall(SYS_capget, &h, d), EINVAL) && h.version == CAP_V3, "capget refuses an unknown version");
    h.version = CAP_V1;
    check(syscall(SYS_capget, &h, d) == 0 && d[0].effective == 0xffffffff, "capget version 1");
    h.version = CAP_V3;
    h.pid = 999999;
    check(fails(syscall(SYS_capget, &h, d), ESRCH), "capget of a missing process");
    h.pid = 0;
    syscall(SYS_capget, &h, d);
    d[0].effective &= ~(1u << CAP_SYS_TIME);
    check(syscall(SYS_capset, &h, d) == 0, "capset drops CAP_SYS_TIME from the effective set");
    clock_gettime(CLOCK_REALTIME, &t);
    check(fails(clock_settime(CLOCK_REALTIME, &t), EPERM), "without CAP_SYS_TIME the clock is refused");
    d[0].effective |= 1u << CAP_SYS_TIME;
    check(syscall(SYS_capset, &h, d) == 0 && clock_settime(CLOCK_REALTIME, &t) == 0, "capset brings it back from the permitted set");
    h.pid = 1;
    check(fails(syscall(SYS_capset, &h, d), EPERM), "capset on another process");
}

static void jail(void)
{
    mkdir("/tmp/jail", 0755);
    mkdir("/tmp/jail/etc", 0755);
    mkdir("/tmp/jail/sub", 0755);
    put("/tmp/jail/etc/marker", "inside\n");
    unlink("/tmp/jail/abs");
    symlink("/etc", "/tmp/jail/abs");
    check(fails(chroot("/tmp/nowhere"), ENOENT), "chroot to a missing folder");
    check(fails(chroot("/tmp/jail/etc/marker"), ENOTDIR), "chroot to a file");
    pid_t child = fork();
    if (child == 0) {
        char cwd[256];
        check(chroot("/tmp/jail") == 0, "chroot");
        check(chdir("/") == 0 && has("/etc/marker", "inside"), "the new root holds the jail's files");
        check(access("/etc/hostname", F_OK) == -1 && errno == ENOENT, "files outside are gone");
        check(getcwd(cwd, sizeof cwd) != NULL && strcmp(cwd, "/") == 0, "getcwd shows /");
        check(chdir("..") == 0 && getcwd(cwd, sizeof cwd) != NULL && strcmp(cwd, "/") == 0, ".. stops at the new root");
        check(has("/../../etc/marker", "inside"), "/../.. stays inside");
        check(has("/abs/marker", "inside"), "an absolute link resolves inside");
        check(chdir("/sub") == 0 && getcwd(cwd, sizeof cwd) != NULL && strcmp(cwd, "/sub") == 0, "chdir inside the jail");
        check(has("../etc/marker", "inside") && has("../../../etc/marker", "inside"), "relative .. stays inside");
        check(put("/made", "x") == 0, "a file made inside");
        _exit(bad ? 1 : 0);
    }
    int status = -1;
    waitpid(child, &status, 0);
    check(WIFEXITED(status) && WEXITSTATUS(status) == 0, "chroot confines paths, .. and absolute links");
    check(access("/tmp/jail/made", F_OK) == 0 && access("/made", F_OK) == -1, "a file made inside the jail is in the jail");
    check(access("/etc/hostname", F_OK) == 0, "the parent is not confined");
}

static volatile int got_sig, got_code, got_value, got_pid, thread_calls;

static void on_usr1(int sig, siginfo_t *si, void *ctx)
{
    (void)ctx;
    got_sig = sig;
    got_code = si->si_code;
    got_value = si->si_value.sival_int;
    got_pid = si->si_pid;
}

static void on_thread(union sigval v)
{
    if (v.sival_int == 77)
        thread_calls++;
}

static mqd_t late_q;

static void *late_send(void *arg)
{
    (void)arg;
    struct timespec pause = {0, 200000000};
    nanosleep(&pause, NULL);
    mq_send(late_q, "late", 4, 3);
    return NULL;
}

static void deadline(struct timespec *t, long ms)
{
    clock_gettime(CLOCK_REALTIME, t);
    t->tv_nsec += ms * 1000000;
    t->tv_sec += t->tv_nsec / 1000000000;
    t->tv_nsec %= 1000000000;
}

static int has_q(mqd_t q)
{
    char text[128] = {0};
    return read(q, text, sizeof text - 1) > 0 && strncmp(text, "QSIZE:12", 8) == 0;
}

static void queues(void)
{
    struct mq_attr a, small = {0, 2, 64, 0};
    char buf[8192];
    unsigned prio = 0;
    mq_unlink("/q1");
    mq_unlink("/q2");
    mq_unlink("/rootq");
    mqd_t q = mq_open("/q1", O_CREAT | O_RDWR, 0600, NULL);
    check(q >= 0, "mq_open creates a queue");
    errno = 0;
    check(STEP("mq_getattr", mq_getattr(q, &a) == 0) && STEP("mq_maxmsg", a.mq_maxmsg == 10)
          && STEP("mq_msgsize", a.mq_msgsize == 8192) && STEP("mq_curmsgs", a.mq_curmsgs == 0)
          && STEP("mq_flags", a.mq_flags == 0), "default attributes 10 x 8192");
    check((fcntl(q, F_GETFD) & FD_CLOEXEC) != 0, "queue descriptors close on exec");
    check(mq_send(q, "low", 3, 1) == 0 && mq_send(q, "high", 4, 5) == 0 && mq_send(q, "high2", 5, 5) == 0, "mq_send");
    check(mq_getattr(q, &a) == 0 && a.mq_curmsgs == 3, "three messages queued");
    check(has_q(q), "reading the descriptor shows QSIZE");
    ssize_t n = mq_receive(q, buf, sizeof buf, &prio);
    check(n == 4 && memcmp(buf, "high", 4) == 0 && prio == 5, "highest priority first");
    n = mq_receive(q, buf, sizeof buf, &prio);
    check(n == 5 && memcmp(buf, "high2", 5) == 0 && prio == 5, "first in, first out within a priority");
    n = mq_receive(q, buf, sizeof buf, &prio);
    check(n == 3 && memcmp(buf, "low", 3) == 0 && prio == 1, "then the low one");
    check(fails(mq_receive(q, buf, 100, NULL), EMSGSIZE), "a buffer smaller than mq_msgsize");
    check(fails(mq_send(q, buf, 8193, 0), EMSGSIZE), "a message over mq_msgsize");
    check(fails(mq_send(q, "x", 1, 32768), EINVAL), "priority 32768 refused");
    check(mq_send(q, "", 0, 0) == 0 && mq_receive(q, buf, sizeof buf, NULL) == 0, "an empty message");
    struct timespec t, t0;
    deadline(&t, 200);
    clock_gettime(CLOCK_MONOTONIC, &t0);
    check(fails(mq_timedreceive(q, buf, sizeof buf, NULL, &t), ETIMEDOUT) && ms_since(&t0) >= 150, "mq_timedreceive times out");
    t.tv_nsec = 2000000000;
    check(fails(mq_timedreceive(q, buf, sizeof buf, NULL, &t), EINVAL), "an invalid timeout");
    late_q = q;
    pthread_t th;
    pthread_create(&th, NULL, late_send, NULL);
    clock_gettime(CLOCK_MONOTONIC, &t0);
    n = mq_receive(q, buf, sizeof buf, &prio);
    long waited = ms_since(&t0);
    pthread_join(th, NULL);
    check(n == 4 && prio == 3 && waited >= 150, "a blocked mq_receive wakes for a message from another thread");
    mqd_t q2 = mq_open("/q2", O_CREAT | O_EXCL | O_RDWR | O_NONBLOCK, 0600, &small);
    errno = 0;
    check(STEP("mq_open", q2 >= 0) && STEP("mq_getattr", mq_getattr(q2, &a) == 0)
          && STEP("mq_maxmsg", a.mq_maxmsg == 2) && STEP("mq_msgsize", a.mq_msgsize == 64)
          && STEP("mq_flags", a.mq_flags == O_NONBLOCK), "mq_open with attributes and O_NONBLOCK");
    check(fails(mq_receive(q2, buf, 64, NULL), EAGAIN), "O_NONBLOCK on an empty queue");
    struct pollfd pf = {q2, POLLIN | POLLOUT, 0};
    check(poll(&pf, 1, 0) == 1 && pf.revents == POLLOUT, "an empty queue polls writable only");
    check(mq_send(q2, "a", 1, 0) == 0 && mq_send(q2, "b", 1, 0) == 0, "fill the queue");
    check(fails(mq_send(q2, "c", 1, 0), EAGAIN), "O_NONBLOCK on a full queue");
    pf.revents = 0;
    check(poll(&pf, 1, 0) == 1 && pf.revents == POLLIN, "a full queue polls readable only");
    int ep = epoll_create1(0);
    struct epoll_event ev = {.events = EPOLLIN, .data.u64 = 5}, got;
    check(epoll_ctl(ep, EPOLL_CTL_ADD, q2, &ev) == 0 && epoll_wait(ep, &got, 1, 0) == 1 && got.data.u64 == 5, "epoll sees the queue");
    close(ep);
    fd_set rs;
    FD_ZERO(&rs);
    FD_SET(q2, &rs);
    struct timeval tv0 = {0, 0};
    check(select(q2 + 1, &rs, NULL, NULL, &tv0) == 1, "select sees the queue");
    struct mq_attr blocking = {0}, old;
    errno = 0;
    check(STEP("mq_setattr", mq_setattr(q2, &blocking, &old) == 0)
          && STEP("the old flags", old.mq_flags == O_NONBLOCK)
          && STEP("mq_getattr", mq_getattr(q2, &a) == 0)
          && STEP("the new flags", a.mq_flags == 0), "mq_setattr clears O_NONBLOCK");
    deadline(&t, 200);
    clock_gettime(CLOCK_MONOTONIC, &t0);
    check(fails(mq_timedsend(q2, "c", 1, 0, &t), ETIMEDOUT) && ms_since(&t0) >= 150, "mq_timedsend times out on a full queue");
    blocking.mq_flags = O_RDWR;
    check(fails(mq_setattr(q2, &blocking, NULL), EINVAL), "mq_setattr refuses flags other than O_NONBLOCK");
    check(fails(mq_getattr(0, &a), EBADF), "mq_getattr on a terminal");
    mqd_t ro = mq_open("/q2", O_RDONLY);
    check(ro >= 0 && fails(mq_send(ro, "x", 1, 0), EBADF), "a read-only descriptor cannot send");
    mq_close(ro);
    mq_close(q2);
    check(fails(mq_open("/q2", O_CREAT | O_EXCL | O_RDWR, 0600, NULL), EEXIST), "O_EXCL on an existing queue");
    check(fails(mq_open("/nosuch", O_RDWR), ENOENT), "a missing queue");
    check(fails(mq_open("/a/b", O_CREAT | O_RDWR, 0600, NULL), EACCES), "a slash inside the name");
    check(fails(mq_open("/", O_CREAT | O_RDWR, 0600, NULL), ENOENT), "an empty name");
    struct mq_attr zero = {0, 0, 64, 0}, huge = {0, 100, 64, 0};
    check(fails(mq_open("/q3", O_CREAT | O_RDWR, 0600, &zero), EINVAL), "zero messages refused");
    mqd_t q3 = mq_open("/q3", O_CREAT | O_RDWR, 0600, &huge);
    check(q3 >= 0, "root may go over the 10 message default");
    mq_close(q3);
    mq_unlink("/q3");
    check(mq_unlink("/q2") == 0 && fails(mq_unlink("/q2"), ENOENT), "mq_unlink");
    struct sigaction sa = {0};
    sa.sa_sigaction = on_usr1;
    sa.sa_flags = SA_SIGINFO;
    sigaction(SIGUSR1, &sa, NULL);
    struct sigevent se = {0};
    se.sigev_notify = SIGEV_SIGNAL;
    se.sigev_signo = SIGUSR1;
    se.sigev_value.sival_int = 1234;
    check(mq_notify(q, &se) == 0, "mq_notify with a signal");
    check(fails(mq_notify(q, &se), EBUSY), "a second registration is busy");
    check(mq_send(q, "ping", 4, 0) == 0, "send to wake the notification");
    for (int i = 0; i < 100 && !got_sig; i++)
        usleep(10000);
    check(got_sig == SIGUSR1 && got_code == SI_MESGQ && got_value == 1234 && got_pid == getpid(), "SIGUSR1 arrives with SI_MESGQ, the value and the sender");
    mq_receive(q, buf, sizeof buf, NULL);
    errno = 0;
    check(STEP("notify once", mq_notify(q, &se) == 0)
          && STEP("remove it", mq_notify(q, NULL) == 0)
          && STEP("notify again", mq_notify(q, &se) == 0)
          && STEP("remove it again", mq_notify(q, NULL) == 0),
          "the registration is single-shot and can be removed");
    se.sigev_notify = 99;
    check(fails(mq_notify(q, &se), EINVAL), "an unknown notification kind");
    memset(&se, 0, sizeof se);
    se.sigev_notify = SIGEV_THREAD;
    se.sigev_notify_function = on_thread;
    se.sigev_value.sival_int = 77;
    check(mq_notify(q, &se) == 0, "mq_notify with SIGEV_THREAD");
    check(mq_send(q, "pong", 4, 0) == 0, "send to wake the thread");
    for (int i = 0; i < 100 && !thread_calls; i++)
        usleep(10000);
    check(thread_calls == 1, "the notification thread ran");
    mq_receive(q, buf, sizeof buf, NULL);
    mqd_t shared = mq_open("/rootq", O_CREAT | O_RDWR, 0644, NULL);
    check(shared >= 0, "a queue for the other user");
    mq_close(shared);
    check(mq_close(q) == 0 && mq_unlink("/q1") == 0, "close and unlink");
}

static void ram(void)
{
    struct statfs s;
    mkdir("/tmp/t", 0755);
    check(fails(mount("none", "/tmp/t", "nosuchfs", 0, NULL), ENODEV), "an unknown file system type");
    check(fails(mount("none", "/tmp/missing", "tmpfs", 0, NULL), ENOENT), "a missing mount point");
    check(mount("none", "/tmp/t", "tmpfs", 0, "size=4m,mode=0755") == 0, "mount tmpfs");
    check(statfs("/tmp/t", &s) == 0 && (long long)s.f_blocks * s.f_bsize > (3 << 20) && (long long)s.f_blocks * s.f_bsize <= (4 << 20), "tmpfs is about 4 MB");
    check(mounted("/tmp/t", "tmpfs"), "/proc/mounts lists it");
    check(put("/tmp/t/file", "hello\n") == 0 && has("/tmp/t/file", "hello"), "write and read on tmpfs");
    check(fails(rmdir("/tmp/t"), EBUSY), "a mount point cannot be removed");
    mkdir("/tmp/t/in", 0755);
    check(mount("none", "/tmp/t/in", "tmpfs", 0, "size=1m") == 0, "a mount inside a mount");
    check(fails(umount2("/tmp/t", 0), EBUSY), "the outer mount is busy");
    check(umount2("/tmp/t", MNT_DETACH) == 0 && !mounted("/tmp/t", "tmpfs") && access("/tmp/t/file", F_OK) == -1, "MNT_DETACH takes both");
    check(fails(umount2("/tmp", 0), EINVAL), "umount2 of a folder that is not mounted");
    check(fails(umount2("/tmp/t", 0x100), EINVAL), "umount2 refuses unknown flags");
    check(fails(umount2("/", 0), EINVAL) || fails(umount2("/", 0), EBUSY), "umount2 of the root");
    check(mount("none", "/tmp/t", "tmpfs", 0, NULL) == 0, "mount tmpfs again");
    check(fails(umount2("/tmp/t", MNT_EXPIRE), EAGAIN) && umount2("/tmp/t", MNT_EXPIRE) == 0, "MNT_EXPIRE takes two calls");
    check(fails(umount2("/tmp/t", MNT_EXPIRE | MNT_DETACH), EINVAL), "MNT_EXPIRE with MNT_DETACH");
    check(mount("none", "/tmp/t", "tmpfs", 0, NULL) == 0 && put("/tmp/t/f", "rw") == 0, "a third tmpfs");
    check(mount(NULL, "/tmp/t", NULL, MS_REMOUNT | MS_RDONLY, NULL) == 0 && put("/tmp/t/g", "x") != 0, "MS_REMOUNT read-only");
    check(mount(NULL, "/tmp/t", NULL, MS_REMOUNT, NULL) == 0 && put("/tmp/t/g", "x") == 0, "MS_REMOUNT read-write");
    check(fails(mount(NULL, "/tmp", NULL, MS_REMOUNT, NULL), EINVAL), "MS_REMOUNT of a folder that is not mounted");
    check(umount2("/tmp/t", MNT_FORCE) == 0, "MNT_FORCE");
    mkdir("/tmp/src", 0755);
    mkdir("/tmp/dst", 0755);
    put("/tmp/src/f", "bound\n");
    check(mount("/tmp/src", "/tmp/dst", NULL, MS_BIND, NULL) == 0 && has("/tmp/dst/f", "bound"), "a bind mount shows the source");
    check(put("/tmp/dst/g", "through\n") == 0 && has("/tmp/src/g", "through"), "writes go to the source");
    check(umount2("/tmp/dst", 0) == 0 && access("/tmp/dst/f", F_OK) == -1, "umount2 of a bind mount");
}

static void disk(const char *kind, const char *dev, const char *vol, const char *point)
{
    char what[160], file[160];
    snprintf(file, sizeof file, "%s/admin.txt", point);
    mkdir(point, 0755);
    if (vol[0] != '-') {
        snprintf(what, sizeof what, "%s: busy while mounted at %s", kind, vol);
        check(fails(mount(dev, point, kind, 0, NULL), EBUSY), what);
        snprintf(what, sizeof what, "%s: umount2 %s", kind, vol);
        check(umount2(vol, 0) == 0 && access(vol, F_OK) == -1, what);
    }
    snprintf(what, sizeof what, "%s: the wrong type is refused", kind);
    check(fails(mount(dev, point, strcmp(kind, "exfat") == 0 ? "vfat" : "exfat", 0, NULL), EINVAL), what);
    snprintf(what, sizeof what, "%s: mount %s on %s", kind, dev, point);
    check(mount(dev, point, kind, 0, NULL) == 0 && mounted(point, strcmp(kind, "bfs") == 0 ? "bramblefs" : kind), what);
    snprintf(what, sizeof what, "%s: write a file", kind);
    check(put(file, kind) == 0, what);
    snprintf(what, sizeof what, "%s: the device is busy while mounted", kind);
    check(fails(mount(dev, "/tmp", kind, 0, NULL), EBUSY), what);
    snprintf(what, sizeof what, "%s: umount2", kind);
    check(umount2(point, 0) == 0 && access(file, F_OK) == -1, what);
    snprintf(what, sizeof what, "%s: read-only mount keeps the file", kind);
    check(mount(dev, point, kind, MS_RDONLY, NULL) == 0 && has(file, kind) && put(file, "no") != 0, what);
    snprintf(what, sizeof what, "%s: umount2 again", kind);
    check(umount2(point, 0) == 0, what);
}

static void disks(int argc, char **argv)
{
    check(fails(mount("/dev/nosuch", "/tmp", "vfat", 0, NULL), ENOENT), "a missing device");
    check(fails(mount("/etc/hostname", "/tmp", "vfat", 0, NULL), ENOTBLK), "a file is not a block device");
    for (int i = 0; i + 3 < argc; i += 4)
        disk(argv[i], argv[i + 1], argv[i + 2], argv[i + 3]);
}

static void nonroot(void)
{
    struct timespec t;
    struct timeval tv;
    struct timex tx;
    struct sched_param p = {10};
    struct cap_head h = {CAP_V3, 0};
    struct cap_data d[2];
    check(getuid() != 0 && geteuid() != 0, "running as another user");
    check(fails(sethostname("evil", 4), EPERM) && fails(setdomainname("evil", 4), EPERM), "host and domain names need root");
    check(fails(reboot(RB_POWER_OFF), EPERM) && fails(reboot(RB_AUTOBOOT), EPERM), "reboot needs root");
    clock_gettime(CLOCK_REALTIME, &t);
    check(fails(clock_settime(CLOCK_REALTIME, &t), EPERM), "clock_settime needs root");
    t.tv_nsec = 2000000000;
    check(fails(clock_settime(CLOCK_REALTIME, &t), EINVAL), "a bad time is refused before the permission check");
    gettimeofday(&tv, NULL);
    check(fails(syscall(SYS_settimeofday, &tv, NULL), EPERM), "settimeofday needs root");
    memset(&tx, 0, sizeof tx);
    check(adjtimex(&tx) == TIME_ERROR, "anyone may read adjtimex");
    tx.modes = ADJ_OFFSET_SS_READ;
    check(adjtimex(&tx) >= 0, "ADJ_OFFSET_SS_READ is a read");
    tx.modes = ADJ_STATUS;
    check(fails(adjtimex(&tx), EPERM), "setting adjtimex needs root");
    tx.modes = ADJ_SETOFFSET;
    check(fails(adjtimex(&tx), EPERM), "ADJ_SETOFFSET needs root");
    mkdir("/tmp/u", 0777);
    check(fails(mount("none", "/tmp/u", "tmpfs", 0, NULL), EPERM), "mount needs root");
    check(fails(mount("none", "/tmp/nowhere", "tmpfs", 0, NULL), ENOENT), "a missing mount point before the permission check");
    check(fails(umount2("/tmp", 0), EPERM), "umount2 needs root");
    check(fails(umount2("/tmp", 0x100), EINVAL), "umount2 checks flags first");
    check(fails(chroot("/tmp"), EPERM), "chroot needs root");
    check(fails(chroot("/tmp/nowhere"), ENOENT), "chroot looks up the path first");
    check(fails(syscall(SYS_sched_setscheduler, 0, SCHED_FIFO, &p), EPERM), "SCHED_FIFO needs root");
    p.sched_priority = 0;
    check(syscall(SYS_sched_setscheduler, 0, SCHED_BATCH, &p) == 0, "SCHED_BATCH does not");
    memset(d, 0xff, sizeof d);
    errno = 0;
    check(STEP("capget", syscall(SYS_capget, &h, d) == 0)
          && STEP("effective set 0 is clear", d[0].effective == 0)
          && STEP("permitted set 0 is clear", d[0].permitted == 0)
          && STEP("effective set 1 is clear", d[1].effective == 0), "a user has no capabilities");
    d[0].effective = d[0].permitted = 1u << CAP_SYS_TIME;
    check(fails(syscall(SYS_capset, &h, d), EPERM), "capset cannot add capabilities");
    memset(d, 0, sizeof d);
    check(syscall(SYS_capset, &h, d) == 0, "capset to nothing is allowed");
    struct mq_attr big = {0, 11, 64, 0};
    check(fails(mq_open("/mine", O_CREAT | O_RDWR, 0600, &big), EINVAL), "over 10 messages needs root");
    check(fails(mq_open("/rootq", O_WRONLY), EACCES), "root's queue is read-only for others");
    mqd_t q = mq_open("/rootq", O_RDONLY);
    check(q >= 0, "but it can be read");
    mq_close(q);
    check(fails(syscall(SYS_mq_unlink, "rootq"), EPERM) && fails(mq_unlink("/rootq"), EACCES), "only the owner may unlink a queue");
    int made = 0;
    mqd_t list[12];
    for (; made < 12; made++) {
        char name[16];
        snprintf(name, sizeof name, "/u%d", made);
        list[made] = mq_open(name, O_CREAT | O_RDWR, 0600, NULL);
        if (list[made] < 0)
            break;
    }
    check(made == 9 && errno == EMFILE, "RLIMIT_MSGQUEUE allows nine default queues");
    for (int i = 0; i < made; i++) {
        char name[16];
        snprintf(name, sizeof name, "/u%d", i);
        mq_close(list[i]);
        mq_unlink(name);
    }
    char *big_block = mmap(NULL, 16 << 20, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    check(big_block != MAP_FAILED && fails(mlock(big_block, 16 << 20), ENOMEM), "RLIMIT_MEMLOCK stops a 16 MB mlock");
    check(mlock(big_block, 4096) == 0 && munlock(big_block, 4096) == 0, "a small mlock is fine");
}

int main(int argc, char **argv)
{
    setvbuf(stdout, NULL, _IONBF, 0);
    const char *what = argc > 1 ? argv[1] : "root";
    if (strcmp(what, "root") == 0) {
        names();
        times();
        sched();
        memory();
        caps();
        jail();
        queues();
        ram();
    } else if (strcmp(what, "disks") == 0) {
        disks(argc - 2, argv + 2);
    } else if (strcmp(what, "nonroot") == 0) {
        nonroot();
    } else if (strcmp(what, "restart") == 0) {
        reboot(RB_AUTOBOOT);
        puts("BAD reboot returned");
        return 1;
    } else if (strcmp(what, "halt") == 0) {
        check(fails(syscall(SYS_reboot, 0xfee1dead, 1, RB_POWER_OFF, NULL), EINVAL), "reboot checks the magic numbers");
        check(fails(syscall(SYS_reboot, 0xfee1dead, 672274793, 0x12345678, NULL), EINVAL), "reboot refuses unknown commands");
        check(reboot(RB_DISABLE_CAD) == 0 && reboot(RB_ENABLE_CAD) == 0, "Ctrl-Alt-Del switches");
        reboot(RB_HALT_SYSTEM);
        puts("BAD reboot returned");
        return 1;
    }
    printf("admin %s: %s\n", what, bad ? "FAILED" : "all ok");
    return bad != 0;
}
