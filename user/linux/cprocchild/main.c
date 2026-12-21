/* Do the children of a program opened *from the desktop* get an identity of their own?
   Built by `make procchild BOARD=wyse` and packed with a manifest that has `window`, so the
   window server runs it as a Proc (src/shell/proc.rs) and not as a child of the shell
   (src/shell/group.rs). A Proc may fork, and the child was a slot with a table of its own,
   which held for a one-threaded tool and broke as soon as the child started a thread of its
   own: such a thread ran on whatever table was loaded then, which was the app's, so its writes
   went into the app's own open files, its crash ended the app, `getpid` in it answered with the
   app's number, and its `exit_group` left its own siblings behind.

   Each case prints one line, `procchild: NAME ok` or `procchild: NAME WRONG ...`, and the
   driver (scripts/wyse-procchild-test.py) reads them off the serial line.

     fd         100 rounds of: the parent opens a pipe and a socketpair, writes a token into
                each, and forks. The child's first thread only starts a second thread, and that
                one closes two of the numbers the child inherited and opens a file, which is
                therefore bound to take one of those very numbers back, writes into it and
                reads it round, and ends the child with what it found. Then the parent reads its
                own pipe and writes and reads its own socketpair: the tokens have to be there,
                on those numbers. Where a child's second thread runs on the app's table, the
                close and the open were the app's, and the parent's pipe is a file by then.
     pid        from the child's second thread: `getpid` is the child's number and not the
                app's, `getppid` is the app's, and `tgkill` by the child's own number finds both
                of the child's threads instead of answering ESRCH, with the signal landing in
                the thread it was aimed at.
     proc       `/proc/CHILD/status` names the child and says the app is its parent while it
                lives, and is gone once the app has waited for it.
     crash      a crash in the child's second thread: the parent lives, SIGCHLD wakes it, and
                the status says which signal the child died of.
     exec       execve from a child with four threads, with the tool's answer read back through
                a pipe, and none of the four threads left behind.
     spawn      posix_spawn of the same tool, the same way.
     exitgroup  exit_group in a child with 8 threads, 50 rounds over, with no thread left behind
                by any round and no child left waiting.
     idle       `waitpid` for a child that sleeps 5 s, framed by `procchild: idle begin`, so the
                driver can measure core 0 over exactly that window: it has to rest, which an app
                that says it is ready every round while it waits for a child stops.
     fd-again   `fd` once more at the end, ten rounds, on the table all of the above left.

   The tool the exec and spawn cases run is `/bin/ls` when the image has one, and the program's
   own file run in listing mode when it does not, since a stick built without coreutils has
   neither `/bin` nor `/usr/bin/ls`. A case that loses its child does not stop the cases after
   it, and the bounds on time are wide on purpose, because this runs under TCG. */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <pthread.h>
#include <sched.h>
#include <signal.h>
#include <spawn.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <dirent.h>
#include <time.h>
#include <unistd.h>

#define FD_ROUNDS 100
#define AGAIN_ROUNDS 10
#define GRP_ROUNDS 50
#define GRP_THREADS 8
#define EXEC_THREADS 4
/* How long the `idle` child sleeps, and so how long the app sits in `waitpid` for it. Two
   minutes, because the picture of the desktop is what says the machine stayed alive through the
   wait, and the clock in its menu bar only moves by the minute. */
#define SLEEP_SECS 70
#define FILE_A "procchild-a.txt"
#define DIR_D "procchild.d"
#define FILE_IN "inside.txt"
#define PIPE_TOKEN "pipe-7"
#define SOCK_TOKEN "sock-9"
#define CHURN "churn-3"
/* How long a thread that means to outlive its process waits before it says so. The parent is
   done with the child long before this, so a byte arriving at all means a thread did. */
#define LINGER_MS 300
#define TOOL_APP "/tmp/procchild.app"

extern char **environ;

static int failures;
static int rp[2] = { -1, -1 }; /* what a child has to say beyond its exit status */
static int held[4];            /* the four numbers one round of `fd` holds in the parent */
static volatile pid_t kid_me;  /* the child's own number, as its first thread learned it */

/* The last few children this program made. Every case already insists on having waited its own
   children out; the list is for the driver, which checks the names against the kernel's own list
   once the program is gone. The oldest give way, since a case that left one behind has already
   said so, and the line has to stay short enough for the console to carry. */
#define MADE_MAX 24
static pid_t made[MADE_MAX];
static int made_n;

static void made_room(pid_t pid) {
    if (pid <= 0)
        return;
    if (made_n == MADE_MAX) {
        memmove(made, made + 1, (MADE_MAX - 1) * sizeof *made);
        made_n = MADE_MAX - 1;
    }
    made[made_n++] = pid;
}

static pid_t counted_fork(void) {
    pid_t pid = fork();
    made_room(pid);
    return pid;
}

#define fork counted_fork
static volatile pid_t first_tid;
static volatile int first_ready;
static volatile int usr_hits;
static volatile int chld_hits;
static const char *tool = "/bin/ls"; /* what the exec and spawn cases run */

static long long now_ms(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (long long) ts.tv_sec * 1000 + ts.tv_nsec / 1000000;
}

static void sleep_ms(long ms) {
    struct timespec ts = { .tv_sec = ms / 1000, .tv_nsec = (ms % 1000) * 1000000L };
    while (nanosleep(&ts, &ts) != 0 && errno == EINTR) {
    }
}

static void say(const char *name, int ok, const char *fmt, ...) {
    va_list ap;
    fputs("procchild: ", stdout);
    fputs(name, stdout);
    if (ok) {
        fputs(" ok\n", stdout);
    } else {
        failures++;
        fputs(" WRONG ", stdout);
        va_start(ap, fmt);
        vfprintf(stdout, fmt, ap);
        va_end(ap);
        fputc('\n', stdout);
    }
    fflush(stdout);
}

static pid_t mytid(void) {
    return (pid_t) syscall(SYS_gettid);
}

static int tgkill_by(pid_t pid, pid_t tid, int sig) {
    int rc = (int) syscall(SYS_tgkill, pid, tid, sig);
    return rc == 0 ? 0 : -errno;
}

/* Waits for one child, however many signals get in the way. */
static int reap(pid_t kid, int *status) {
    for (;;) {
        pid_t got = waitpid(kid, status, 0);
        if (got == kid)
            return 0;
        if (got < 0 && errno != EINTR)
            return -1;
    }
}

/* That no child is left to wait for, which is how a case says it took all of its own with it. */
static int no_child_left(void) {
    int status;
    pid_t left;
    errno = 0;
    left = waitpid(-1, &status, WNOHANG);
    return left == -1 && errno == ECHILD;
}

/* ---- what a child says to its parent, on a pipe the churning cases never touch ---- */

static void kid_say(const char *fmt, ...) {
    va_list ap;
    char buf[256];
    int n;
    size_t left;
    va_start(ap, fmt);
    n = vsnprintf(buf, sizeof buf, fmt, ap);
    va_end(ap);
    if (n <= 0)
        return;
    left = (size_t) n;
    while (left > 0) {
        ssize_t w = write(rp[1], buf, left);
        if (w <= 0)
            break;
        left -= (size_t) w;
    }
}

/* Everything the children said. The read gives up rather than wait, so that a child with
   nothing to say cannot stop its parent, and the parent only asks once the child is gone. */
static void parent_heard(char *out, size_t cap) {
    size_t got = 0;
    out[0] = 0;
    for (int i = 0; i < 60 && got + 1 < cap; i++) {
        ssize_t n = read(rp[0], out + got, cap - 1 - got);
        if (n > 0) {
            got += (size_t) n;
            out[got] = 0;
            continue;
        }
        if (n == 0 || errno != EAGAIN)
            break;
        sleep_ms(5);
    }
}

static void open_report(void) {
    if (pipe(rp) < 0) {
        say("begin", 0, "no report pipe (errno %d)", errno);
        exit(2);
    }
    fcntl(rp[0], F_SETFL, O_NONBLOCK);
    fcntl(rp[0], F_SETFD, FD_CLOEXEC);
    fcntl(rp[1], F_SETFD, FD_CLOEXEC);
}

/* One number out of the `key=value;` text a child wrote, or -1 when it is not there. */
static long grab(const char *text, const char *key) {
    char pat[40];
    const char *p;
    snprintf(pat, sizeof pat, "%s=", key);
    p = strstr(text, pat);
    return p ? strtol(p + strlen(pat), 0, 10) : -1;
}

/* ---- the threads a child means to outlive, and whether it did ---- */

static void *linger_thread(void *arg) {
    int fd = (int) (long) arg;
    sleep_ms(LINGER_MS);
    if (write(fd, "x", 1) < 0)
        return 0;
    return 0;
}

/* How many of them said they are still here, watching `fd` for `ms`. */
static int lingered(int fd, int ms) {
    char buf[64];
    int total = 0;
    fcntl(fd, F_SETFL, fcntl(fd, F_GETFL) | O_NONBLOCK);
    /* Rounds, not the clock. What a forked windowed app reads as CLOCK_MONOTONIC is not a wall
       clock — one run of 20 Dec 2026 read 573187 ms and then 136586 ms at 37 s of uptime — so a
       wait bounded by it can end before anything has happened. Every wait here counts rounds. */
    for (int round = 0; round * 20 < ms; round++) {
        struct pollfd p = { .fd = fd, .events = POLLIN };
        ssize_t got;
        if (poll(&p, 1, 20) <= 0)
            continue;
        got = read(fd, buf, sizeof buf);
        if (got > 0)
            total += (int) got;
    }
    return total;
}

/* ---- fd: a child's thread must not be able to touch what the parent holds ---- */

/* The child's second thread, and the whole point of the case: the two closes and the open have
   to be the child's own, and the open has to land on the number the close just freed. */
static void *churn_thread(void *arg) {
    char back[32];
    int fd, n;
    (void) arg;
    if (close(held[0]) != 0 || close(held[2]) != 0)
        _exit(1);
    fd = open(FILE_A, O_RDWR | O_CREAT | O_TRUNC, 0644);
    if (fd < 0)
        _exit(1);
    if (fd != held[0])
        _exit(3);
    n = (int) write(fd, CHURN, strlen(CHURN));
    if (n != (int) strlen(CHURN))
        _exit(4);
    if (lseek(fd, 0, SEEK_SET) < 0)
        _exit(5);
    n = (int) read(fd, back, sizeof back);
    close(fd);
    unlink(FILE_A);
    _exit(n == (int) strlen(CHURN) && memcmp(back, CHURN, (size_t) n) == 0 ? 0 : 2);
    return 0;
}

/* Reads what came on `fd`, however the calls fall, with an end. */
static int read_some(int fd, char *out, size_t cap, int ms) {
    size_t got = 0;
    out[0] = 0;
    for (int round = 0; got + 1 < cap && round * 2 < ms; round++) {
        ssize_t n = read(fd, out + got, cap - 1 - got);
        if (n > 0) {
            got += (size_t) n;
            out[got] = 0;
            if (got >= strlen(PIPE_TOKEN))
                break;
            continue;
        }
        if (n == 0)
            break;
        if (errno != EINTR && errno != EAGAIN)
            break;
        sleep_ms(2);
    }
    return (int) got;
}

/* The parent's own view after one round. 0 with the reason in `why` when the app's descriptors
   are not what they were, which is what a child's thread running on the app's table leaves. */
static int check_held(char *why, size_t cap) {
    char back[32];
    int n;
    for (int i = 0; i < 4; i++) {
        if (fcntl(held[i], F_GETFD) < 0) {
            snprintf(why, cap, "fd %d is not open any more (errno %d)", held[i], errno);
            return 0;
        }
    }
    n = read_some(held[0], back, sizeof back, 500);
    if (n != (int) strlen(PIPE_TOKEN) || memcmp(back, PIPE_TOKEN, (size_t) n) != 0) {
        snprintf(why, cap, "the pipe on fd %d read back `%s` in %d bytes instead of `%s`", held[0], back, n, PIPE_TOKEN);
        return 0;
    }
    if (write(held[2], SOCK_TOKEN, strlen(SOCK_TOKEN)) != (int) strlen(SOCK_TOKEN)) {
        snprintf(why, cap, "the socketpair write on fd %d failed (errno %d)", held[2], errno);
        return 0;
    }
    n = read_some(held[3], back, sizeof back, 500);
    if (n != (int) strlen(SOCK_TOKEN) || memcmp(back, SOCK_TOKEN, (size_t) n) != 0) {
        snprintf(why, cap, "the socketpair on fd %d read back `%s` in %d bytes", held[3], back, n);
        return 0;
    }
    return 1;
}

static void case_fd(int rounds, const char *name) {
    char why[240] = "";
    int bad = 0, round = 0;
    unlink(FILE_A);
    for (round = 0; round < rounds; round++) {
        int status = 0, ok;
        if (pipe(held) < 0 || socketpair(AF_UNIX, SOCK_STREAM, 0, &held[2]) < 0) {
            snprintf(why, sizeof why, "round %d: no pipe or socketpair (errno %d)", round, errno);
            bad = 1;
            break;
        }
        fcntl(held[0], F_SETFL, O_NONBLOCK);
        fcntl(held[3], F_SETFL, fcntl(held[3], F_GETFL) | O_NONBLOCK);
        if (write(held[1], PIPE_TOKEN, strlen(PIPE_TOKEN)) != (int) strlen(PIPE_TOKEN)) {
            snprintf(why, sizeof why, "round %d: the pipe took nothing (errno %d)", round, errno);
            bad = 1;
            break;
        }
        pid_t kid = fork();
        if (kid < 0) {
            snprintf(why, sizeof why, "round %d: no child (errno %d)", round, errno);
            bad = 1;
            break;
        }
        if (kid == 0) {
            pthread_t th;
            if (pthread_create(&th, 0, churn_thread, 0) != 0)
                _exit(7);
            pthread_join(th, 0);
            _exit(6);
        }
        if (reap(kid, &status) < 0) {
            snprintf(why, sizeof why, "round %d: no answer from the child (errno %d)", round, errno);
            bad = 1;
            break;
        }
        if (!WIFEXITED(status) || WEXITSTATUS(status) != 0) {
            snprintf(why, sizeof why, "round %d: the child left %d%s", round, status, WIFSIGNALED(status) ? ", killed by a signal" : "");
            bad = 1;
            break;
        }
        ok = check_held(why, sizeof why);
        snprintf(why + strlen(why), sizeof why - strlen(why), " (round %d held %d %d %d %d)", round, held[0], held[1], held[2], held[3]);
        for (int i = 0; i < 4; i++)
            close(held[i]);
        if (!ok) {
            bad = 1;
            break;
        }
    }
    unlink(FILE_A);
    if (bad)
        say(name, 0, "%s", why);
    else
        say(name, 1, "");
}

/* ---- pid: the child's own number, from its second thread ---- */

static void on_usr(int n) {
    (void) n;
    usr_hits++;
}

/* The child's first thread is the process. The signal the second thread sends by the child's
   own number has to come back here, which needs this thread alive to be woken for it. */
static void *first_thread_run(void *arg) {
    int hits;
    (void) arg;
    first_tid = mytid();
    kid_say("t1.pid=%d t1.tid=%d;", getpid(), first_tid);
    first_ready = 1;
    for (int i = 0; i < 200 && (hits = usr_hits) == 0; i++)
        sleep_ms(2);
    kid_say("t1.usr1=%d;", hits);
    return 0;
}

static void *second_thread_run(void *arg) {
    pid_t me = getpid(), pp = getppid(), tid = mytid();
    int tk_self = -1, tk_first = -1, tk_sig = -1, hits = 0;
    (void) arg;
    for (int i = 0; i < 300 && !first_ready; i++)
        sleep_ms(2);
    if (first_ready) {
        tk_self = tgkill_by(kid_me, tid, 0);
        tk_first = tgkill_by(kid_me, first_tid, 0);
        tk_sig = tgkill_by(kid_me, first_tid, SIGUSR1);
        for (int i = 0; i < 200 && (hits = usr_hits) == 0; i++)
            sleep_ms(2);
    }
    kid_say("t2.pid=%d t2.ppid=%d t2.tid=%d t2.tksel=%d t2.tkt1=%d t2.tksig=%d t2.usr1=%d t2.maindiff=%d;", me, pp, tid, tk_self, tk_first, tk_sig, hits, (int) (tid != kid_me));
    return 0;
}

static void case_pid(void) {
    struct sigaction sa;
    int bad = 0;
    int status = 0;
    char heard[600] = "", why[240] = "";
    pid_t kid;
    memset(&sa, 0, sizeof sa);
    sa.sa_handler = on_usr;
    sigemptyset(&sa.sa_mask);
    sigaction(SIGUSR1, &sa, 0);
    first_tid = 0;
    first_ready = 0;
    usr_hits = 0;
    kid = fork();
    if (kid < 0) {
        say("pid", 0, "no child (errno %d)", errno);
        return;
    }
    if (kid == 0) {
        pthread_t a, b;
        kid_me = getpid();
        kid_say("main.pid=%d main.ppid=%d;", kid_me, getppid());
        if (pthread_create(&a, 0, first_thread_run, 0) != 0)
            kid_say("no first thread;");
        if (pthread_create(&b, 0, second_thread_run, 0) != 0)
            kid_say("no second thread;");
        pthread_join(a, 0);
        pthread_join(b, 0);
        _exit(0);
    }
    if (reap(kid, &status) < 0) {
        say("pid", 0, "no answer from the child (errno %d)", errno);
        return;
    }
    parent_heard(heard, sizeof heard);
    if (strstr(heard, "no first thread") || strstr(heard, "no second thread")) {
        snprintf(why, sizeof why, "the child could not start its threads: %s", heard);
        bad = 1;
    } else if (grab(heard, "main.pid") != kid || grab(heard, "t1.pid") != kid || grab(heard, "t2.pid") != kid) {
        snprintf(why, sizeof why, "getpid inside the child of %d gave `%s`", (int) kid, heard);
        bad = 1;
    } else if (grab(heard, "main.ppid") != getpid() || grab(heard, "t2.ppid") != getpid()) {
        snprintf(why, sizeof why, "getppid inside the child gave `%s`, expected %d", heard, (int) getpid());
        bad = 1;
    } else if (grab(heard, "t2.tksel") != 0) {
        snprintf(why, sizeof why, "tgkill of the child's own thread by the child's number gave `%s`", heard);
        bad = 1;
    } else if (grab(heard, "t2.tkt1") != 0) {
        snprintf(why, sizeof why, "tgkill of the child's first thread by the child's number gave `%s`", heard);
        bad = 1;
    } else if (grab(heard, "t2.tksig") != 0 || (grab(heard, "t1.usr1") < 1 && grab(heard, "t2.usr1") < 1)) {
        snprintf(why, sizeof why, "a signal sent by the child's own number did not come: `%s`", heard);
        bad = 1;
    } else if (grab(heard, "t2.maindiff") != 1) {
        snprintf(why, sizeof why, "a thread of the child carries the process number as its tid: `%s`", heard);
        bad = 1;
    }
    say("pid", !bad, "%s", why);
}

/* ---- proc: the process list knows the child, and forgets it ---- */

static int read_small(const char *path, char *out, size_t cap) {
    int fd = open(path, O_RDONLY), n;
    out[0] = 0;
    if (fd < 0)
        return -1;
    n = (int) read(fd, out, cap - 1);
    close(fd);
    if (n < 0)
        return -1;
    out[n] = 0;
    return n;
}

static void case_proc(void) {
    char path[64], text[1024], want[40], why[240] = "";
    int status = 0;
    pid_t kid = fork();
    if (kid < 0) {
        say("proc", 0, "no child (errno %d)", errno);
        return;
    }
    if (kid == 0) {
        sleep_ms(900);
        _exit(0);
    }
    snprintf(path, sizeof path, "/proc/%d/status", kid);
    snprintf(want, sizeof want, "PPid:\t%d", (int) getpid());
    if (read_small(path, text, sizeof text) <= 0)
        snprintf(why, sizeof why, "%s gives nothing (errno %d)", path, errno);
    else if (!strstr(text, "procchild"))
        snprintf(why, sizeof why, "%s says `%.100s`", path, text);
    else if (!strstr(text, want))
        snprintf(why, sizeof why, "%s says `%.100s` and has no `%s` in it", path, text, want);
    else if (reap(kid, &status) < 0)
        snprintf(why, sizeof why, "no answer from the child (errno %d)", errno);
    else if (read_small(path, text, sizeof text) > 0)
        snprintf(why, sizeof why, "%s still says `%.100s` after the child was waited for", path, text);
    else if (!no_child_left())
        snprintf(why, sizeof why, "a child of this round is still there to wait for");
    say("proc", why[0] == 0, "%s", why);
}

/* ---- crash: a child's thread dies, the app lives and is told ---- */

static void *crash_thread(void *arg) {
    (void) arg;
    sleep_ms(200);
    *(volatile int *) (long) 0x20 = 1;
    return 0;
}

static void on_chld(int n) {
    (void) n;
    chld_hits++;
}

static void case_crash(void) {
    struct sigaction sa;
    int status = 0, woke = 0, gave = 0, err = 0, rounds = 0;
    char heard[600] = "";
    pid_t kid;
    chld_hits = 0;
    memset(&sa, 0, sizeof sa);
    sa.sa_handler = on_chld;
    sa.sa_flags = SA_RESTART;
    sigaction(SIGCHLD, &sa, 0);
    kid = fork();
    if (kid < 0) {
        say("crash", 0, "no child (errno %d)", errno);
        return;
    }
    if (kid == 0) {
        pthread_t a;
        if (pthread_create(&a, 0, crash_thread, 0) != 0)
            _exit(9);
        sleep_ms(9000);
        kid_say("crash.thread=%d;", getpid());
        _exit(0);
    }
    for (rounds = 0; rounds < 3000; rounds++) {
        int got = waitpid(kid, &status, WNOHANG);
        if (got == kid) {
            woke = 1;
            break;
        }
        if (got < 0 && errno != EINTR) {
            gave = got;
            err = errno;
            break;
        }
        sleep_ms(10);
    }
    signal(SIGCHLD, SIG_DFL);
    parent_heard(heard, sizeof heard);
    if (!woke) {
        char path[64], text[400];
        int alive, known;
        snprintf(path, sizeof path, "/proc/%d/status", (int) kid);
        alive = kill(kid, 0) == 0;
        known = read_small(path, text, sizeof text) > 0;
        say("crash", 0, "the child %d never ended: %d waits, waitpid gave %d (errno %d), kill says %s, /proc %s, %d SIGCHLD hits, it said `%s`",
            (int) kid, rounds, gave, err, alive ? "alive" : "gone",
            known ? "knows it" : "does not know it", chld_hits, heard);
    } else if (!chld_hits)
        say("crash", 0, "the child left %d and no SIGCHLD came", status);
    else if (!WIFSIGNALED(status))
        say("crash", 0, "the child left %d, which is not a signal", status);
    else if (WTERMSIG(status) != SIGSEGV)
        say("crash", 0, "the child died of %d, not of %d", WTERMSIG(status), SIGSEGV);
    else if (strstr(heard, "crash.thread"))
        say("crash", 0, "the child's first thread lived to talk after its second crashed: `%s`", heard);
    else if (!no_child_left())
        say("crash", 0, "a child is still there to wait for");
    else
        say("crash", 1, "");
}

/* ---- exec and spawn: a child that takes another program ---- */

static int seed_tree(void) {
    int fd;
    if (mkdir(DIR_D, 0777) != 0 && errno != EEXIST)
        return 0;
    fd = open(DIR_D "/" FILE_IN, O_WRONLY | O_CREAT | O_TRUNC, 0644);
    if (fd < 0)
        return 0;
    if (write(fd, "here\n", 5) != 5) {
        close(fd);
        return 0;
    }
    close(fd);
    return 1;
}

static void rm_tree(void) {
    unlink(DIR_D "/" FILE_IN);
    rmdir(DIR_D);
}

static void drain(int fd, char *out, size_t cap);
static void tool_args(const char *which, char *const **argv);

/* What a program that would not start was refused with. An `execve` that fails leaves the
   child with nothing but its exit status to say so with, so the child folds the errno into it. */
static const char *lost_word(int status) {
    static char word[48];
    if (WIFSIGNALED(status))
        snprintf(word, sizeof word, "killed by signal %d", WTERMSIG(status));
    else if (WEXITSTATUS(status) > 127)
        snprintf(word, sizeof word, "execve gave errno %d", WEXITSTATUS(status) - 128);
    else
        snprintf(word, sizeof word, "it ran and left code %d", WEXITSTATUS(status));
    return word;
}

/* Which program to run, decided by running it once for real. `/bin/NAME` is where PATH points
   and `/bin` holds a zero-byte stub for every shell command on this image, which answers
   `access(X_OK)` and cannot be execd at all, so a candidate is only a tool if a child can
   exec it and it prints the file it was pointed at. The last candidate is this program's own
   file asked to list a directory, which is the same execve and the same pipe either way. */
#define CAND_MAX 5
static const char *cand[] = { "/bin/ls", "/Packages/ls.app", "/usr/bin/ls", "/tmp/procchild-tool.app", "/tmp/procchild.app" };
static char tool_said[CAND_MAX][180];
static char tool_note[120];

static int tool_runs(const char *which) {
    int fds[2], status = 0, ok_run;
    char out[512];
    char *const *args;
    pid_t kid;
    tool_note[0] = 0;
    if (pipe(fds) < 0)
        return 0;
    tool_args(which, &args);
    kid = fork();
    if (kid < 0) {
        close(fds[0]);
        close(fds[1]);
        snprintf(tool_note, sizeof tool_note, "no child to try it with (errno %d)", errno);
        return 0;
    }
    if (kid == 0) {
        close(fds[0]);
        if (dup2(fds[1], STDOUT_FILENO) < 0)
            _exit(8);
        close(fds[1]);
        execv(args[0], args);
        _exit(errno > 0 && errno < 127 ? 128 + errno : 1);
    }
    close(fds[1]);
    drain(fds[0], out, sizeof out);
    close(fds[0]);
    /* Running as a tool means the exec took and the program left by itself saying something.
       Which words it says is up to it: /bin/ls in this image is a stub, and the tool the tests
       carry prints its own name, so the check cannot be for a particular listing. */
    ok_run = reap(kid, &status) == 0 && WIFEXITED(status) && WEXITSTATUS(status) == 0 && out[0] != 0;
    if (!ok_run)
        snprintf(tool_note, sizeof tool_note, "%s%s", lost_word(status), out[0] ? "" : ", and said nothing");
    return ok_run;
}

static const char *pick_tool(void) {
    for (unsigned i = 0; i < sizeof cand / sizeof *cand; i++) {
        struct stat st;
        tool_said[i][0] = 0;
        if (stat(cand[i], &st) != 0) {
            snprintf(tool_said[i], sizeof tool_said[i], "%s: no such file (errno %d)", cand[i], errno);
            continue;
        }
        if (!S_ISREG(st.st_mode)) {
            snprintf(tool_said[i], sizeof tool_said[i], "%s: not a regular file", cand[i]);
            continue;
        }
        if (access(cand[i], X_OK) != 0) {
            snprintf(tool_said[i], sizeof tool_said[i], "%s: not executable (errno %d)", cand[i], errno);
            continue;
        }
        if (tool_runs(cand[i]))
            return cand[i];
        snprintf(tool_said[i], sizeof tool_said[i], "%s (%ld bytes): %s", cand[i], (long) st.st_size, tool_note);
    }
    return 0;
}

/* What the image offers, said out loud: the case that follows runs one of these, and a reader
   of the log cannot otherwise tell a kernel that will not exec from an image that has nothing
   to exec. */
static void case_tool(void) {
    char why[620];
    size_t n = 0;
    why[0] = 0;
    for (unsigned i = 0; i < sizeof tool_said / sizeof *tool_said; i++) {
        int left = (int) sizeof why - (int) n - 1;
        if (tool_said[i][0] == 0 || left < 8)
            continue;
        n += (size_t) snprintf(why + n, (size_t) left, "%s; ", tool_said[i]);
    }
    if (tool)
        say("tool", 1, "%s runs (refused: %s)", tool, why);
    else
        say("tool", 0, "nothing in this image can be execd: %s", why);
}

/* Everything a descriptor said before it closed. */
static void drain(int fd, char *out, size_t cap) {
    size_t got = 0;
    out[0] = 0;
    while (got + 1 < cap) {
        struct pollfd p = { .fd = fd, .events = POLLIN };
        ssize_t n;
        if (poll(&p, 1, 25000) <= 0)
            break;
        n = read(fd, out + got, cap - 1 - got);
        if (n <= 0)
            break;
        got += (size_t) n;
        out[got] = 0;
    }
}

/* Whether what came back on the pipe could only have been written by the program we execed.
   A tool that lists a directory answers with the name we planted in it; the tool the tests
   carry answers with its own name and the argument it was given. Either is proof, and a reader
   can tell which from the line itself. */
static int heard_the_tool(const char *out, char *why) {
    const char *line;
    if (strstr(out, FILE_IN))
        return 1;
    if ((line = strstr(out, "procchild-tool ran with")) != 0)
        return 1;
    snprintf(why, 200, "the tool answered with `%.150s`", out);
    return 0;
}

static void tool_args(const char *which, char *const **argv) {
    static char *args[4];
    args[0] = (char *) which;
    args[1] = strcmp(which, TOOL_APP) == 0 ? (char *) "list" : (char *) DIR_D;
    args[2] = strcmp(which, TOOL_APP) == 0 ? (char *) DIR_D : (char *) 0;
    args[3] = 0;
    *argv = args;
}

static void case_exec(void) {
    int rep[2], fds[2], status = 0, bad;
    char out[8192], why[240] = "", why_line[200] = "";
    char *const *args;
    pid_t kid;
    if (!seed_tree()) {
        say("exec", 0, "cannot make %s/%s (errno %d)", DIR_D, FILE_IN, errno);
        return;
    }
    if (tool == 0) {
        say("exec", 0, "nothing in this image runs as a tool");
        rm_tree();
        return;
    }
    tool_args(tool, &args);
    if (pipe(rep) < 0 || pipe(fds) < 0) {
        say("exec", 0, "no pipe (errno %d)", errno);
        rm_tree();
        return;
    }
    kid = fork();
    if (kid < 0) {
        close(rep[0]);
        close(rep[1]);
        say("exec", 0, "no child (errno %d)", errno);
        rm_tree();
        return;
    }
    if (kid == 0) {
        pthread_t th[EXEC_THREADS];
        for (int i = 0; i < EXEC_THREADS; i++) {
            if (pthread_create(&th[i], 0, linger_thread, (void *) (long) rep[1]) != 0)
                _exit(9);
        }
        close(rep[0]);
        close(fds[0]);
        if (dup2(fds[1], STDOUT_FILENO) < 0)
            _exit(8);
        close(fds[1]);
        execv(args[0], args);
        _exit(errno > 0 && errno < 127 ? 128 + errno : 1);
    }
    close(rep[1]);
    close(fds[1]);
    drain(fds[0], out, sizeof out);
    close(fds[0]);
    if (reap(kid, &status) < 0)
        snprintf(why, sizeof why, "no answer from the child (errno %d)", errno);
    else if (!WIFEXITED(status) || WEXITSTATUS(status) != 0)
        snprintf(why, sizeof why, "%s would not run: %s", args[0], lost_word(status));
    else if (!heard_the_tool(out, why_line))
        snprintf(why, sizeof why, "%.200s", why_line);
    else if ((bad = lingered(rep[0], LINGER_MS / 1000 + 500)) != 0)
        snprintf(why, sizeof why, "%d of the %d threads the child had are still running after its exec", bad, EXEC_THREADS);
    else if (!no_child_left())
        snprintf(why, sizeof why, "a child is still there to wait for");
    close(rep[0]);
    rm_tree();
    say("exec", why[0] == 0, "%s", why);
}

static void case_spawn(void) {
    posix_spawn_file_actions_t fa;
    int fds[2], status = 0, rc, acts = 0;
    char out[8192], why[240] = "", why_line[200] = "";
    char *const *args;
    pid_t kid = -1;
    if (!seed_tree()) {
        say("spawn", 0, "cannot make %s/%s (errno %d)", DIR_D, FILE_IN, errno);
        return;
    }
    if (tool == 0) {
        say("spawn", 0, "nothing in this image runs as a tool");
        rm_tree();
        return;
    }
    tool_args(tool, &args);
    if (pipe(fds) < 0) {
        say("spawn", 0, "no pipe (errno %d)", errno);
        rm_tree();
        return;
    }
    acts = posix_spawn_file_actions_init(&fa) == 0;
    if (acts)
        posix_spawn_file_actions_adddup2(&fa, fds[1], STDOUT_FILENO);
    rc = posix_spawn(&kid, args[0], acts ? &fa : 0, 0, args, environ);
    made_room(kid);
    close(fds[1]);
    if (rc != 0 || kid <= 0) {
        snprintf(why, sizeof why, "posix_spawn of %s gave %d (errno %d)", args[0], rc, errno);
        if (kid > 0)
            reap(kid, &status);
    } else {
        drain(fds[0], out, sizeof out);
        if (reap(kid, &status) < 0)
            snprintf(why, sizeof why, "no answer from the child (errno %d)", errno);
        else if (!WIFEXITED(status) || WEXITSTATUS(status) != 0)
            snprintf(why, sizeof why, "%s would not run: %s", args[0], lost_word(status));
            else if (!heard_the_tool(out, why_line))
                snprintf(why, sizeof why, "%.200s", why_line);
        else if (!no_child_left())
            snprintf(why, sizeof why, "a child is still there to wait for");
    }
    if (acts)
        posix_spawn_file_actions_destroy(&fa);
    close(fds[0]);
    rm_tree();
    say("spawn", why[0] == 0, "%s", why);
}

/* ---- exit_group: the end of a child is the end of every thread of it ---- */

static char why_out[240];

static void case_exitgroup(void) {
    int rep[2], status = 0, round, bad = 0;
    why_out[0] = 0;
    if (pipe(rep) < 0) {
        say("exitgroup", 0, "no pipe (errno %d)", errno);
        return;
    }
    for (round = 0; round < GRP_ROUNDS; round++) {
        pid_t kid = fork();
        if (kid < 0) {
            snprintf(why_out, sizeof why_out, "round %d: no child (errno %d)", round, errno);
            bad = 1;
            break;
        }
        if (kid == 0) {
            pthread_t th[GRP_THREADS];
            for (int i = 0; i < GRP_THREADS; i++) {
                if (pthread_create(&th[i], 0, linger_thread, (void *) (long) rep[1]) != 0)
                    _exit(20);
            }
            close(rep[0]);
            sleep_ms(20);
            syscall(SYS_exit_group, 7);
            _exit(0);
        }
        if (reap(kid, &status) < 0) {
            snprintf(why_out, sizeof why_out, "round %d: no answer from the child (errno %d)", round, errno);
            bad = 1;
            break;
        }
        if (!WIFEXITED(status) || WEXITSTATUS(status) != 7) {
            snprintf(why_out, sizeof why_out, "round %d: the child left %d%s", round, status, WIFSIGNALED(status) ? ", killed by a signal" : "");
            bad = 1;
            break;
        }
    }
    close(rep[1]);
    if (!bad && lingered(rep[0], LINGER_MS / 1000 + 500)) {
        snprintf(why_out, sizeof why_out, "threads of a child that ended are still running");
        bad = 1;
    }
    if (!bad && !no_child_left()) {
        snprintf(why_out, sizeof why_out, "a child is still there to wait for");
        bad = 1;
    }
    close(rep[0]);
    say("exitgroup", !bad, "%s", why_out);
}

/* ---- idle: the app waits for its child, and core 0 is left alone ---- */

static void case_idle(void) {
    long long from = now_ms();
    int status = 0;
    pid_t kid = fork();
    if (kid < 0) {
        say("idle", 0, "no child (errno %d)", errno);
        return;
    }
    if (kid == 0) {
        sleep(SLEEP_SECS);
        _exit(0);
    }
    printf("procchild: idle begin child %d\n", (int) kid);
    fflush(stdout);
    if (reap(kid, &status) < 0) {
        say("idle", 0, "no answer from the child (errno %d)", errno);
        return;
    }
    from = now_ms() - from;
    if (!WIFEXITED(status) || WEXITSTATUS(status) != 0)
        say("idle", 0, "the child left %d", status);
    else if (from < SLEEP_SECS * 1000 - 500)
        say("idle", 0, "the wait for a %d s child was over in %lld ms", SLEEP_SECS, from);
    else if (!no_child_left())
        say("idle", 0, "a child is still there to wait for");
    else
        say("idle", 1, "");
}

/* Whether a child the program made is still a process the kernel answers for. Each case already
   insists it waited its own children; this is the sweep over all of them, at the end, through
   /proc - which for a program with a window is the kernel's own list of what is alive. */
static int kids_accounted(char *why, size_t cap) {
    int left = 0;
    for (int i = 0; i < made_n; i++) {
        char path[32];
        long text[64];
        snprintf(path, sizeof path, "/proc/%d/status", (int) made[i]);
        if (read_small(path, (char *) text, sizeof text) > 0) {
            if (left < 3)
                snprintf(why + strlen(why), cap - strlen(why), " /proc still has %d", (int) made[i]);
            left++;
        } else if (kill(made[i], 0) == 0 && errno == EPERM) {
            snprintf(why + strlen(why), cap - strlen(why), " kill still knows %d", (int) made[i]);
            left++;
        }
    }
    return left;
}

/* The program's own file run as a tool: list a directory, so that the exec and spawn cases have
   something to read back on a stick that has no ls. */
static int list_as_tool(char *dir) {
    struct dirent *de;
    DIR *d = opendir(dir);
    if (!d)
        return 1;
    while ((de = readdir(d)) != 0) {
        if (de->d_name[0] == '.')
            continue;
        printf("%s\n", de->d_name);
    }
    closedir(d);
    fflush(stdout);
    return 0;
}

int main(int argc, char **argv) {
    if (argc > 1 && strcmp(argv[1], "list") == 0)
        return list_as_tool(argc > 2 ? argv[2] : ".");
    printf("procchild: begin pid %d\n", getpid());
    fflush(stdout);
    open_report();
    tool = pick_tool();
    case_tool();
    case_fd(FD_ROUNDS, "fd");
    case_pid();
    case_proc();
    case_crash();
    case_exec();
    case_spawn();
    case_exitgroup();
    case_idle();
    case_fd(AGAIN_ROUNDS, "fd-again");
    {
        char kids[MADE_MAX * 8], left[120] = "";
        size_t used = 0;
        int still = kids_accounted(left, sizeof left);
        for (int i = 0; i < made_n; i++)
            used += (size_t) snprintf(kids + used, sizeof kids - used, "%s%d", i ? "," : "", (int) made[i]);
        printf("procchild: end failures %d tool %s kids %s accounted %d%s\n", failures,
               tool ? tool : "none", made_n ? kids : "none", made_n - still,
               still ? left : "");
        fflush(stdout);
        if (still)
            failures++;
    }
    fflush(stdout);
    return failures ? 1 : 0;
}
