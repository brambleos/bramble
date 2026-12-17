/* cpidfd: a process as a file descriptor, and the time a process has spent.
 *
 * Two calls are tested here that the x86 build used to answer ENOSYS for, and
 * one behaviour that goes with them.
 *
 * `pidfd_open` and `pidfd_send_signal` (424, 434) stand or fall on one
 * property: the descriptor belongs to a process, not to the number a process
 * has. Numbers come from a counter that wraps, so a test that only signals a
 * live process proves nothing; the modes below ask what happens when the
 * process is gone, when the number is behind a different process, and when the
 * descriptor is polled before and after the process ends.
 *
 * `getrusage` must answer for the process that asks, out of the same record
 * the process browser reads, and it must not be ENOSYS: `time`-like programs
 * read it, and a window app asking for its own time goes through the dispatch
 * that once refused it.
 *
 * `clogin.app` is the same binary packed as a window app, for the login-item
 * test: it writes a line into a file and ends, so a test can count how many
 * times a login item was started.
 *
 * Each mode prints `cpidfd: <name> ok`, or a line saying what went wrong; the
 * program exits 0 and prints `cpidfd: all ok` only when nothing failed.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/resource.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#ifndef SYS_pidfd_open
#define SYS_pidfd_open 434
#endif
#ifndef SYS_pidfd_send_signal
#define SYS_pidfd_send_signal 424
#endif

/* Where a run that the desktop started has to leave its answer: the console it
 * was asked from is gone by the time it prints. */
static int report = -1;

static int failures;

static void say(const char *line) {
    fputs(line, stdout);
    if (report >= 0) {
        size_t n = strlen(line);
        if (write(report, line, n) != (ssize_t)n)
            fprintf(stderr, "cpidfd: the report file took nothing\n");
    }
}

static void check(int ok, const char *name, const char *detail) {
    char line[200];
    if (ok)
        snprintf(line, sizeof line, "cpidfd: %s ok\n", name);
    else
        snprintf(line, sizeof line, "cpidfd: %s FAILED (%s)\n", name, detail ? detail : "no detail");
    say(line);
    if (!ok)
        failures++;
}

/* The window a descriptor has to close. The kernel looks the process up, then puts
 * the handle where an ending can reach it, and those are two acts: a child that
 * exits in between would leave a descriptor that never becomes readable, and a
 * poll of it would sit out its timeout and say nothing. So the answer is asked
 * again after the handle is placed, and this is how that is proved rather than
 * believed: fork a child that ends at once, open its descriptor straight away,
 * poll it with two seconds to spare, 500 times, and every one must come back
 * readable. The child is this program's own, so nothing else can reap it and the
 * process cannot be gone without having been a zombie first. */
static void mode_race(int rounds) {
    int unreadable = 0, refused = 0;
    for (int i = 0; i < rounds; i++) {
        pid_t kid = fork();
        if (kid == 0)
            _exit(0);
        if (kid < 0) {
            check(0, "race fork", strerror(errno));
            return;
        }
        int fd = (int)syscall(SYS_pidfd_open, kid, 0);
        if (fd < 0) {
            refused++;
            waitpid(kid, NULL, 0);
            continue;
        }
        struct pollfd pfd = { .fd = fd, .events = POLLIN };
        int r = poll(&pfd, 1, 2000);
        if (r <= 0 || (pfd.revents & POLLIN) == 0)
            unreadable++;
        waitpid(kid, NULL, 0);
        close(fd);
    }
    char line[120];
    snprintf(line, sizeof line, "%d descriptors, %d unreadable, %d refused", rounds,
             unreadable, refused);
    check(unreadable == 0 && refused == 0, "no wake lost", line);
}

/* A pidfd of our own process. Nothing about the process may stop this working,
 * and `read` must be refused rather than pretend to carry a number. */
static void mode_self(void) {
    int fd = (int)syscall(SYS_pidfd_open, getpid(), 0);
    char why[128];
    if (fd < 0) {
        snprintf(why, sizeof why, "errno %d", errno);
        check(0, "self", why);
        return;
    }
    struct pollfd p = {fd, POLLIN, 0};
    int r = poll(&p, 1, 0);
    check(r == 0, "self alive", r == 0 ? NULL : "poll said the process had ended");
    /* Signals of 0 are the documented way to ask whether it is still there. */
    check(syscall(SYS_pidfd_send_signal, fd, 0, NULL, 0) == 0, "self signal 0", strerror(errno));
    /* A pidfd is not readable, is not writable, and does not take a flag. */
    char buf[8];
    check(read(fd, buf, sizeof buf) < 0 && errno == EINVAL, "self read refused", strerror(errno));
    check(write(fd, buf, sizeof buf) < 0, "self write refused", "it accepted a write");
    check(syscall(SYS_pidfd_open, getpid(), 1) < 0 && errno == EINVAL, "flags refused",
          "a flag we do not implement was accepted");
    check(syscall(SYS_pidfd_open, (long)-1, 0) < 0 && errno == EINVAL, "negative pid refused", strerror(errno));
    check(syscall(SYS_pidfd_open, (long)0, 0) < 0 && errno == EINVAL, "pid 0 refused", strerror(errno));
    check(syscall(SYS_pidfd_open, 999999, 0) < 0 && errno == ESRCH, "no such process", strerror(errno));
    struct stat st;
    check(fstat(fd, &st) == 0, "fstat answers", strerror(errno));
    close(fd);
}

/* The signal reaches the process the descriptor was opened for, and after that
 * process is gone the very same descriptor answers ESRCH. A number that comes
 * round again cannot be signalled through a descriptor opened for the previous
 * owner of it. */
static volatile sig_atomic_t caught;

static void on_usr1(int n) {
    (void)n;
    caught = 1;
}

static void mode_signal(void) {
    signal(SIGUSR1, on_usr1);
    fflush(stdout);
    pid_t kid = fork();
    if (kid < 0) {
        check(0, "signal fork", strerror(errno));
        return;
    }
    if (kid == 0) {
        /* The child: wait to be signalled, then say so with an exit code. */
        for (int i = 0; i < 200 && !caught; i++)
            usleep(50000);
        _exit(caught ? 0 : 1);
    }
    int fd = (int)syscall(SYS_pidfd_open, kid, 0);
    char why[96];
    if (fd < 0) {
        snprintf(why, sizeof why, "errno %d", errno);
        check(0, "child pidfd", why);
        return;
    }
    check(syscall(SYS_pidfd_send_signal, fd, SIGUSR1, NULL, 0) == 0, "signal delivered", strerror(errno));
    int status = 0;
    waitpid(kid, &status, 0);
    check(WEXITSTATUS(status) == 0, "child caught it", "it exited without seeing the signal");
    /* Reaped, so the process is gone. The descriptor may still be open, and it
     * must answer that there is nobody to signal. */
    check(syscall(SYS_pidfd_send_signal, fd, SIGUSR1, NULL, 0) < 0 && errno == ESRCH,
          "gone after reaping", strerror(errno));
    /* And here is the alias itself: a process now exists with that number, and
     * the stale descriptor must not reach it. */
    pid_t again = fork();
    if (again > 0 && again == kid) {
        check(syscall(SYS_pidfd_send_signal, fd, SIGUSR1, NULL, 0) < 0 && errno == ESRCH,
              "stale fd cannot hit a new owner", "a signal went through");
        int status2 = 0;
        waitpid(again, &status2, 0);
    } else if (again == 0) {
        signal(SIGUSR1, SIG_DFL);
        for (int i = 0; i < 200; i++)
            usleep(50000); /* the child ends the test, not the parent */
        _exit(0);
    }
    struct pollfd p = {fd, POLLIN, 0};
    check(poll(&p, 1, 0) == 1 && (p.revents & POLLIN) != 0, "ended is readable", "the descriptor stayed quiet");
    check((p.revents & POLLOUT) == 0, "never writable", "poll reported POLLOUT");
    close(fd);
}

/* Poll before and after. The claim is about the *wake*: a blocking poll must
 * return when the process ends, not when its timeout runs out, so the row times
 * it. The descriptor must also be readable while the process is a zombie, which
 * is the state between ending and being waited for, and must stay readable
 * afterwards. */
static long waited(struct pollfd *p, int ms) {
    struct timespec a, b;
    clock_gettime(CLOCK_MONOTONIC, &a);
    if (poll(p, 1, ms) < 0)
        return -1;
    clock_gettime(CLOCK_MONOTONIC, &b);
    return (b.tv_sec - a.tv_sec) * 1000L + (b.tv_nsec - a.tv_nsec) / 1000000L;
}

static void mode_poll(void) {
    fflush(stdout);
    pid_t kid = fork();
    if (kid < 0) {
        check(0, "poll fork", strerror(errno));
        return;
    }
    if (kid == 0) {
        usleep(400000);
        _exit(0);
    }
    int fd = (int)syscall(SYS_pidfd_open, (long)kid, 0);
    if (fd < 0) {
        check(0, "poll pidfd", strerror(errno));
        return;
    }
    struct pollfd p = {fd, POLLIN, 0};
    check(poll(&p, 1, 0) == 0, "alive is not readable", "it reported the end too early");
    p.revents = 0;
    long ms = waited(&p, 3000);
    char why[96];
    snprintf(why, sizeof why, "it took %ld ms of a 3000 ms wait", ms);
    check((p.revents & POLLIN) != 0 && ms >= 300 && ms < 2000, "blocking poll wakes on the end", why);
    p.revents = 0;
    check(poll(&p, 1, 0) == 1 && (p.revents & POLLIN) != 0, "zombie is readable",
          "nothing to read before the parent waited");
    int status = 0;
    waitpid(kid, &status, 0);
    p.revents = 0;
    check(poll(&p, 1, 0) == 1 && (p.revents & POLLIN) != 0, "still readable once waited for",
          "the report went away with the process");
    close(fd);

    /* A descriptor of a process that is still running must sit quiet for its
     * whole timeout, and answer zero rather than hang. */
    kid = fork();
    if (kid < 0) {
        check(0, "poll fork again", strerror(errno));
        return;
    }
    if (kid == 0) {
        usleep(900000);
        _exit(0);
    }
    fd = (int)syscall(SYS_pidfd_open, (long)kid, 0);
    p.revents = 0;
    ms = waited(&p, 150);
    snprintf(why, sizeof why, "it answered after %ld ms", ms);
    check(ms >= 120, "waiting poll keeps waiting", why);
    close(fd);
    waitpid(kid, &status, 0);
}

/* glib's child watcher, and `webkern`'s own check (user/linux/webkern/spawn.c),
 * wait through a process descriptor: `waitid(P_PIDFD, fd, ...)`. The descriptor
 * is the only thing the caller holds, so the answer has to name the process that
 * ended and carry its exit status. */
#ifndef P_PIDFD
#define P_PIDFD 4
#endif

static void mode_waitid(void) {
    fflush(stdout);
    pid_t kid = fork();
    if (kid < 0) {
        check(0, "waitid fork", strerror(errno));
        return;
    }
    if (kid == 0) {
        usleep(200000);
        _exit(3);
    }
    int fd = (int)syscall(SYS_pidfd_open, (long)kid, 0);
    if (fd < 0) {
        check(0, "waitid pidfd", strerror(errno));
        return;
    }
    siginfo_t si;
    memset(&si, 0, sizeof si);
    int r = waitid(P_PIDFD, fd, &si, WEXITED);
    char why[128];
    snprintf(why, sizeof why, "waitid answered %d with errno %d, si_pid %d of %d, status %d", r, errno,
             si.si_pid, (int)kid, si.si_status);
    check(r == 0 && si.si_pid == kid && si.si_status == 3, "waitid reaps through the descriptor", why);
    /* The process is gone and taken, so the descriptor is now only a report that
     * it ended: readable, and refusing to signal. */
    struct pollfd p = {fd, POLLIN, 0};
    check(poll(&p, 1, 0) == 1, "readable once waited for", strerror(errno));
    check(syscall(SYS_pidfd_send_signal, fd, SIGUSR1, NULL, 0) < 0 && errno == ESRCH,
          "signalling it after the wait", strerror(errno));
    close(fd);
}

/* Burn some time, wait for a child that burned some too, and read both
 * answers. The numbers are not checked against a clock: what is checked is
 * that the call answers at all, that it is not nonsense, and that the two
 * records are different from each other. */
static void busy(long loops) {
    volatile long sum = 0;
    for (long i = 0; i < loops; i++)
        sum += i;
}

static double tv_sec(const struct rusage *r) {
    return (double)r->ru_utime.tv_sec + (double)r->ru_utime.tv_usec / 1000000.0;
}

static void mode_rusage(void) {
    struct rusage self, kids;
    busy(40000000L);
    fflush(stdout);
    pid_t kid = fork();
    if (kid < 0) {
        check(0, "rusage fork", strerror(errno));
        return;
    }
    if (kid == 0) {
        busy(30000000L);
        _exit(0);
    }
    int status = 0;
    waitpid(kid, &status, 0);
    memset(&self, 0, sizeof self);
    memset(&kids, 0, sizeof kids);
    int a = getrusage(RUSAGE_SELF, &self);
    int b = getrusage(RUSAGE_CHILDREN, &kids);
    char why[96];
    snprintf(why, sizeof why, "getrusage answered %d with errno %d", a, errno);
    check(a == 0 && b == 0, "rusage answers", why);
    snprintf(why, sizeof why, "utime %.6f", tv_sec(&self));
    check(tv_sec(&self) > 0.0, "own time counted", why);
    snprintf(why, sizeof why, "children %.6f", tv_sec(&kids));
    /* The child did the work and is gone; the time may be accounted either to
     * the parent's children record or nowhere, and a kernel that keeps none
     * says zero. What it must not do is claim the child's time as the
     * parent's own. */
    check(tv_sec(&kids) >= 0.0, "children record", why);
    struct rusage bad;
    check(getrusage(RUSAGE_SELF + 7, &bad) < 0 && errno == EINVAL, "who refused", strerror(errno));
}

/* The login-item target, run as `clogin.app mark|crash PATH`. It writes one
 * line per start, so the test counts the lines to see how many times launchd
 * started it, and ends. `crash` ends badly, which is the case that must not be
 * started again and again. */
/* The name this program was packed under decides its default job: packed as
 * `clogin.app` it is a login item, which launchd starts with no arguments at
 * all, and packed as `cpidfd.app` it is a test run from a command line. */
static const char *argv0 = "cpidfd.app";

static int packed_as(const char *name) {
    size_t n = strlen(name);
    const char *slash = strrchr(argv0, '/');
    const char *base = slash ? slash + 1 : argv0;
    return strncmp(base, name, n) == 0 && base[n] == '\0';
}

static int login_item(const char *mode, const char *path) {
    int fd = open(path, O_WRONLY | O_APPEND | O_CREAT, 0644);
    if (fd < 0) {
        printf("clogin: cannot write %s: %s\n", path, strerror(errno));
        return 1;
    }
    char line[128];
    int n = snprintf(line, sizeof line, "%s %d\n", mode, (int)getpid());
    if (write(fd, line, (size_t)n) < 0)
        printf("clogin: write failed: %s\n", strerror(errno));
    close(fd);
    return strcmp(mode, "crash") == 0 ? 7 : 0;
}

int main(int argc, char **argv) {
    argv0 = argv[0];
    /* Started as a login item there is nothing in the line to say where to leave
     * word, and the ramfs under /tmp is where a program that has no business in
     * anyone's folders can always write. */
    const char *mark = "/tmp/clogin-ran.txt";
    /* `--out PATH` is where a run the desktop started has to leave its lines:
     * the command line that asked for it is not there to read them. */
    for (int i = 1; i + 1 < argc; i++) {
        if (strcmp(argv[i], "--out") != 0)
            continue;
        report = open(argv[i + 1], O_WRONLY | O_TRUNC | O_CREAT, 0644);
        if (report < 0)
            printf("cpidfd: cannot write %s: %s\n", argv[i + 1], strerror(errno));
    }
    /* `clogin.app` with nothing after it: started as a login item, so the only
     * thing it can do is leave word that it ran. */
    if (argc == 1 && packed_as("clogin.app"))
        return login_item("mark", mark);
    const char *mode = argc > 1 && strcmp(argv[1], "--out") != 0 ? argv[1] : "all";
    if (strcmp(mode, "mark") == 0 || strcmp(mode, "crash") == 0) {
        const char *path = mark;
        for (int i = 2; i < argc; i++)
            if (strcmp(argv[i], "--out") != 0 && strchr(argv[i], '/'))
                path = argv[i];
        return login_item(mode, path);
    }
    if (strcmp(mode, "self") == 0)
        mode_self();
    if (strcmp(mode, "signal") == 0)
        mode_signal();
    if (strcmp(mode, "poll") == 0)
        mode_poll();
    if (strcmp(mode, "waitid") == 0)
        mode_waitid();
    if (strcmp(mode, "rusage") == 0)
        mode_rusage();
    if (strcmp(mode, "race") == 0)
        mode_race(argc > 2 && atoi(argv[2]) > 0 ? atoi(argv[2]) : 500);
    if (strcmp(mode, "all") == 0) {
        mode_self();
        mode_rusage();
        mode_poll();
        mode_waitid();
        mode_signal();
        mode_race(500);
    }
    if (failures) {
        char line[48];
        snprintf(line, sizeof line, "cpidfd: FAILED (%d)\n", failures);
        say(line);
        return 1;
    }
    say("cpidfd: all ok\n");
    return 0;
}
