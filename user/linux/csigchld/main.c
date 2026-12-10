#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <sched.h>
#include <signal.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/select.h>
#include <sys/signalfd.h>
#include <sys/time.h>
#include <sys/wait.h>
#include <termios.h>
#include <time.h>
#include <unistd.h>

static uint64_t seed = 88172645463325252ull;
static FILE *logf;

static uint64_t rnd(void) {
    seed ^= seed << 13;
    seed ^= seed >> 7;
    seed ^= seed << 17;
    return seed;
}

static long now_ms(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec * 1000 + t.tv_nsec / 1000000;
}

static void say(const char *fmt, ...) {
    char buf[512];
    va_list ap;
    va_start(ap, fmt);
    vsnprintf(buf, sizeof buf, fmt, ap);
    va_end(ap);
    fputs(buf, stdout);
    fflush(stdout);
    if (logf) {
        fputs(buf, logf);
        fflush(logf);
    }
}

static void jitter(int max_us) {
    int r = (int)(rnd() % 4);
    if (r == 0) return;
    if (r == 1) {
        sched_yield();
        return;
    }
    usleep((useconds_t)(rnd() % (uint64_t)max_us));
}

static volatile sig_atomic_t got_chld, got_alarm, left;
static const char *where = "";
static int iteration, lost, slow;

static void on_chld(int sig) {
    (void)sig;
    got_chld = 1;
}

static void on_alarm(int sig) {
    (void)sig;
    got_alarm = 1;
}

static void reap_in_handler(int sig) {
    (void)sig;
    int saved = errno, st;
    while (waitpid(-1, &st, WNOHANG) > 0) left--;
    got_chld = 1;
    errno = saved;
}

static void ticks(int on) {
    struct itimerval v = {{on ? 5 : 0, 0}, {on ? 5 : 0, 0}};
    setitimer(ITIMER_REAL, &v, NULL);
}

static void watchdog(void) {
    got_alarm = 0;
    slow = 0;
    ticks(1);
}

static int zombie(void) {
    siginfo_t si;
    memset(&si, 0, sizeof si);
    return waitid(P_ALL, 0, &si, WEXITED | WNOHANG | WNOWAIT) == 0 && si.si_pid != 0;
}

static int stuck(void) {
    if (!got_alarm) return 0;
    got_alarm = 0;
    if (got_chld) {
        say("LOST: %s: the SIGCHLD handler ran but the wait did not return (iteration %d)\n", where, iteration);
    } else if (zombie()) {
        say("LOST: %s: a child exited but the wait did not end (iteration %d)\n", where, iteration);
    } else if (++slow < 6) {
        return 0;
    } else {
        say("HANG: %s: no child exited in 30 s (iteration %d)\n", where, iteration);
    }
    lost++;
    return 1;
}

static void reap_rest(void) {
    int st;
    while (left > 0 && waitpid(-1, &st, 0) > 0) left--;
    left = 0;
}

static pid_t child(int i) {
    pid_t pid = fork();
    if (pid == 0) {
        int how = (int)(rnd() % 4);
        if (how == 1) jitter(2000);
        if (how == 2) execl("/bin/true", "true", (char *)NULL);
        if (how == 3) execl("/Applications/csigchld.app", "csigchld", "exit", "7", (char *)NULL);
        _exit(i & 0x3f);
    }
    return pid;
}

static void install(void (*f)(int), int sig, int flags) {
    struct sigaction sa;
    memset(&sa, 0, sizeof sa);
    sa.sa_handler = f;
    sa.sa_flags = flags;
    sigemptyset(&sa.sa_mask);
    sigaction(sig, &sa, NULL);
}

static void reap_all(void) {
    int st;
    while (left > 0 && waitpid(-1, &st, WNOHANG) > 0) left--;
}

static void progress(void) {
    if ((iteration + 1) % 500 == 0) say("%s: %d rounds\n", where, iteration + 1);
}

static void spawn(int most) {
    left = 1 + (int)(rnd() % (uint64_t)most);
    for (int k = left; k > 0; k--) child(iteration);
    jitter(3000);
    watchdog();
}

static void with_sigsuspend(int n) {
    sigset_t none;
    sigemptyset(&none);
    where = "sigsuspend";
    for (iteration = 0; iteration < n && lost < 3; iteration++) {
        spawn(3);
        while (left > 0) {
            got_chld = 0;
            reap_all();
            if (left == 0) break;
            while (!got_chld && !got_alarm) sigsuspend(&none);
            if (stuck()) reap_rest();
        }
        ticks(0);
        progress();
    }
}

static void with_handler_reaping(int n) {
    sigset_t none;
    sigemptyset(&none);
    where = "sigsuspend with a SIGCHLD handler that reaps";
    install(reap_in_handler, SIGCHLD, SA_RESTART);
    for (iteration = 0; iteration < n && lost < 3; iteration++) {
        spawn(3);
        while (left > 0) {
            got_chld = 0;
            sigsuspend(&none);
            if (stuck()) reap_rest();
        }
        ticks(0);
        progress();
    }
    install(on_chld, SIGCHLD, 0);
}

static void with_pselect(int n, int use_ppoll) {
    sigset_t none;
    sigemptyset(&none);
    where = use_ppoll ? "ppoll with a signal mask" : "pselect with a signal mask";
    int fds[2];
    if (pipe(fds) != 0) {
        lost++;
        return;
    }
    for (iteration = 0; iteration < n && lost < 3; iteration++) {
        spawn(2);
        while (left > 0) {
            got_chld = 0;
            reap_all();
            if (left == 0) break;
            while (!got_chld && !got_alarm) {
                if (use_ppoll) {
                    struct pollfd p = {fds[0], POLLIN, 0};
                    ppoll(&p, 1, NULL, &none);
                } else {
                    fd_set r;
                    FD_ZERO(&r);
                    FD_SET(fds[0], &r);
                    pselect(fds[0] + 1, &r, NULL, NULL, NULL, &none);
                }
            }
            if (stuck()) reap_rest();
        }
        ticks(0);
        progress();
    }
    close(fds[0]);
    close(fds[1]);
}

static void with_signalfd(int n) {
    sigset_t block;
    sigemptyset(&block);
    sigaddset(&block, SIGCHLD);
    int fd = signalfd(-1, &block, SFD_CLOEXEC);
    if (fd < 0) {
        lost++;
        return;
    }
    where = "poll on a signalfd";
    for (iteration = 0; iteration < n && lost < 3; iteration++) {
        spawn(3);
        ticks(0);
        int waited = 0;
        while (left > 0) {
            reap_all();
            if (left == 0) break;
            struct pollfd p = {fd, POLLIN, 0};
            int r = poll(&p, 1, 5000);
            if (r > 0) {
                struct signalfd_siginfo si;
                read(fd, &si, sizeof si);
                continue;
            }
            if (zombie()) {
                say("LOST: %s: a child exited but the signalfd stayed empty (iteration %d)\n", where, iteration);
            } else if (++waited < 6) {
                continue;
            } else {
                say("HANG: %s: no child exited in 30 s (iteration %d)\n", where, iteration);
            }
            lost++;
            reap_rest();
        }
        progress();
    }
    close(fd);
}

static void with_waitpid(int n) {
    where = "a blocking waitpid";
    for (iteration = 0; iteration < n && lost < 3; iteration++) {
        pid_t pid = child(iteration);
        jitter(3000);
        watchdog();
        int st;
        pid_t r;
        for (;;) {
            r = waitpid(pid, &st, 0);
            if (r == pid || errno != EINTR) break;
            if (!got_alarm) continue;
            got_alarm = 0;
            if (waitpid(pid, &st, WNOHANG) == pid) {
                say("LOST: %s: the child exited but waitpid kept waiting (iteration %d)\n", where, iteration);
                lost++;
                r = pid;
                break;
            }
            if (++slow < 6) continue;
            break;
        }
        ticks(0);
        if (r != pid) {
            say("HANG: %s did not return the child at iteration %d (%d)\n", where, iteration, (int)r);
            lost++;
        }
        progress();
    }
}

static pid_t noisy[4];

static void noise_start(void) {
    int a[2], b[2];
    if (pipe(a) != 0 || pipe(b) != 0) return;
    for (int k = 0; k < 4; k++) {
        noisy[k] = fork();
        if (noisy[k] != 0) continue;
        signal(SIGCHLD, SIG_DFL);
        sigset_t none;
        sigemptyset(&none);
        sigprocmask(SIG_SETMASK, &none, NULL);
        char c = 0;
        for (;;) {
            if (k == 0) {
                write(a[1], &c, 1);
                read(b[0], &c, 1);
            } else if (k == 1) {
                read(a[0], &c, 1);
                write(b[1], &c, 1);
            } else {
                for (volatile uint32_t j = (uint32_t)(rnd() % 4000000); j > 0; j--) {
                }
                getppid();
            }
            if (rnd() % 16 == 0) sched_yield();
        }
    }
    close(a[0]);
    close(a[1]);
    close(b[0]);
    close(b[1]);
}

static void noise_stop(void) {
    for (int k = 0; k < 4; k++) {
        if (noisy[k] <= 0) continue;
        kill(noisy[k], SIGKILL);
        waitpid(noisy[k], NULL, 0);
        noisy[k] = 0;
    }
}

static int c_patterns(int n, int loud, const char *only) {
    install(on_chld, SIGCHLD, 0);
    install(on_alarm, SIGALRM, 0);
    sigset_t block;
    sigemptyset(&block);
    sigaddset(&block, SIGCHLD);
    sigprocmask(SIG_BLOCK, &block, NULL);
    if (loud) noise_start();
    struct {
        const char *name;
        void (*run)(int);
    } list[] = {{"sigsuspend", with_sigsuspend}, {"handler", with_handler_reaping}, {"waitpid", with_waitpid}, {"signalfd", with_signalfd}};
    int failed = 0;
    for (size_t k = 0; k < 6; k++) {
        const char *name = k < 4 ? list[k].name : k == 4 ? "pselect" : "ppoll";
        if (only && strcmp(only, name) != 0) continue;
        long t0 = now_ms();
        lost = 0;
        if (k < 4) list[k].run(n);
        else with_pselect(n, k == 5);
        say("%s: %s %d rounds in %ld ms, %d lost\n", name, lost ? "FAILED" : "ok", iteration, now_ms() - t0, lost);
        failed |= lost != 0;
    }
    noise_stop();
    sigprocmask(SIG_UNBLOCK, &block, NULL);
    return !failed;
}

static char seen[65536];
static size_t got;

static int expect(int fd, const char *want, int ms) {
    long end = now_ms() + ms;
    for (;;) {
        seen[got] = 0;
        if (strstr(seen, want)) return 1;
        long left = end - now_ms();
        if (left <= 0) return 0;
        struct pollfd p = {fd, POLLIN, 0};
        if (poll(&p, 1, (int)left) <= 0) continue;
        if (got + 4096 >= sizeof seen) {
            memmove(seen, seen + sizeof seen / 2, got - sizeof seen / 2);
            got -= sizeof seen / 2;
        }
        ssize_t n = read(fd, seen + got, sizeof seen - 1 - got);
        if (n <= 0) return 0;
        got += (size_t)n;
    }
}

static pid_t login(int *master) {
    int m = posix_openpt(O_RDWR | O_NOCTTY);
    char name[64];
    if (m < 0 || grantpt(m) != 0 || unlockpt(m) != 0 || ptsname_r(m, name, sizeof name) != 0) return -1;
    struct winsize w = {24, 80, 0, 0};
    ioctl(m, TIOCSWINSZ, &w);
    pid_t pid = fork();
    if (pid == 0) {
        close(m);
        setsid();
        int s = open(name, O_RDWR);
        if (s < 0 || ioctl(s, TIOCSCTTY, 0) != 0) _exit(90);
        dup2(s, 0);
        dup2(s, 1);
        dup2(s, 2);
        if (s > 2) close(s);
        setenv("TERM", "xterm-256color", 1);
        setenv("SHELL", "/bin/zsh", 1);
        chdir(getenv("HOME") ? getenv("HOME") : "/");
        execl("/bin/zsh", "-zsh", (char *)NULL);
        _exit(91);
    }
    *master = m;
    return pid;
}

static const char *lines[] = {
    "rm /Applications/csigchld-none.app; mv /Applications/csigchld-none.app /tmp/",
    "/bin/true",
    "x=$(/bin/echo hi); [ $x = hi ]",
    "/bin/echo a | /bin/cat | /bin/cat >/dev/null",
    "/bin/true & wait",
    "csigchld.app exit 3; [ $? = 3 ]",
    "/bin/false || /bin/true",
    "(/bin/true)",
    "/bin/true &",
    "y=$(csigchld.app exit 0)",
};

static void type(int fd, const char *text) {
    size_t len = strlen(text);
    size_t at = 0;
    while (at < len) {
        size_t chunk = (rnd() % 3 == 0) ? 1 + rnd() % 8 : len - at;
        if (chunk > len - at) chunk = len - at;
        write(fd, text + at, chunk);
        at += chunk;
        if (at < len) jitter(4000);
    }
}

static int zsh_stress(int n) {
    int m;
    pid_t zsh = login(&m);
    if (zsh < 0 || !expect(m, "# ", 20000)) {
        say("FAILED: no zsh prompt\n");
        return 0;
    }
    long t0 = now_ms();
    char line[256], want[32];
    int missed = 0, i;
    for (i = 0; i < n && missed < 3; i++) {
        const char *cmd = lines[rnd() % (sizeof lines / sizeof lines[0])];
        snprintf(line, sizeof line, "%s; echo O\"\"K%d\r", cmd, i);
        snprintf(want, sizeof want, "OK%d\r\n", i);
        got = 0;
        jitter(5000);
        type(m, line);
        if (!expect(m, want, 20000)) {
            say("LOST: zsh (pid %d) did not finish line %d within 20 s: %s\n", (int)zsh, i, cmd);
            kill(zsh, SIGCHLD);
            if (!expect(m, want, 5000)) {
                say("HANG: zsh did not go on after kill -CHLD either; it printed: %.300s\n", seen + (got > 300 ? got - 300 : 0));
                kill(zsh, SIGKILL);
                return 0;
            }
            say("  zsh went on after kill -CHLD: it had missed SIGCHLD\n");
            missed++;
        }
        if (rnd() % 2) expect(m, "# ", 3000);
        if ((i + 1) % 100 == 0) say("zsh: %d lines in %ld ms\n", i + 1, now_ms() - t0);
    }
    write(m, "exit\r", 5);
    int st;
    long end = now_ms() + 10000;
    while (waitpid(zsh, &st, WNOHANG) == 0 && now_ms() < end) usleep(10000);
    say("zsh: %s %d lines in %ld ms, %d missed SIGCHLD\n", missed ? "FAILED" : "ok", i, now_ms() - t0, missed);
    return !missed;
}

static int detached(int n) {
    char log[] = "/tmp/csigchld-XXXXXX";
    int fd = mkstemp(log);
    if (fd < 0) return 0;
    close(fd);
    pid_t pid = fork();
    if (pid == 0) {
        setsid();
        int null = open("/dev/null", O_RDWR);
        dup2(null, 0);
        dup2(null, 1);
        dup2(null, 2);
        logf = fopen(log, "w");
        _exit(zsh_stress(n) ? 0 : 1);
    }
    int st = 0;
    while (waitpid(pid, &st, 0) < 0 && errno == EINTR) {
    }
    FILE *f = fopen(log, "r");
    char line[512];
    while (f && fgets(line, sizeof line, f)) {
        if (strncmp(line, "zsh: ", 5) == 0 && !strstr(line, "missed")) continue;
        say("detached %s", line);
    }
    if (f) fclose(f);
    unlink(log);
    return WIFEXITED(st) && WEXITSTATUS(st) == 0;
}

static int loud_zsh(int n) {
    noise_start();
    int ok = zsh_stress(n);
    noise_stop();
    return ok;
}

int main(int argc, char **argv) {
    seed ^= (uint64_t)now_ms() * 2654435761u ^ (uint64_t)getpid();
    if (argc > 2 && strcmp(argv[1], "exit") == 0) return atoi(argv[2]);
    if (argc < 3) {
        printf("usage: csigchld c|loud N [pattern] | zsh|loudzsh|detached N | all N LINES DETACHED | exit CODE\n");
        return 2;
    }
    int n = atoi(argv[2]);
    int ok;
    if (strcmp(argv[1], "c") == 0) ok = c_patterns(n, 0, argc > 3 ? argv[3] : NULL);
    else if (strcmp(argv[1], "loud") == 0) ok = c_patterns(n, 1, argc > 3 ? argv[3] : NULL);
    else if (strcmp(argv[1], "zsh") == 0) ok = zsh_stress(n);
    else if (strcmp(argv[1], "loudzsh") == 0) ok = loud_zsh(n);
    else if (strcmp(argv[1], "detached") == 0) ok = detached(n);
    else if (strcmp(argv[1], "all") == 0 && argc > 4) {
        ok = c_patterns(n, 1, NULL);
        ok &= c_patterns(n, 0, NULL);
        ok &= loud_zsh(atoi(argv[3]));
        ok &= detached(atoi(argv[4]));
    }
    else return 2;
    say(ok ? "csigchld ok\n" : "csigchld FAILED\n");
    return ok ? 0 : 1;
}
