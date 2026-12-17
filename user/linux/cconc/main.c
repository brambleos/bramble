#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <signal.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define CAP 65536

struct sess {
    char tag;
    int m;
    pid_t pid;
    char name[64];
    char buf[CAP];
    size_t got;
    long bytes;
    int closed;
};

static struct sess s[2] = {{.tag = 'a'}, {.tag = 'b'}};
static FILE *report;
static int failures;

static long now_ms(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec * 1000 + t.tv_nsec / 1000000;
}

static void note(const char *fmt, ...) {
    char line[256];
    va_list ap;
    va_start(ap, fmt);
    vsnprintf(line, sizeof line, fmt, ap);
    va_end(ap);
    fprintf(report, "%s\n", line);
    fflush(report);
}

static void check(int ok, const char *fmt, ...) {
    char line[256];
    va_list ap;
    va_start(ap, fmt);
    vsnprintf(line, sizeof line, fmt, ap);
    va_end(ap);
    note("%s %s", line, ok ? "ok" : "FAILED");
    if (!ok) failures++;
}

static void pump(int ms) {
    long end = now_ms() + ms;
    for (;;) {
        struct pollfd p[2] = {{s[0].m, POLLIN, 0}, {s[1].m, POLLIN, 0}};
        long left = end - now_ms();
        if (poll(p, 2, left > 0 ? (int)left : 0) <= 0 && left <= 0) return;
        for (int i = 0; i < 2; i++) {
            if (!(p[i].revents & (POLLIN | POLLHUP)) || s[i].closed) continue;
            if (s[i].got + 4096 >= CAP) {
                memmove(s[i].buf, s[i].buf + CAP / 2, s[i].got - CAP / 2);
                s[i].got -= CAP / 2;
            }
            ssize_t n = read(s[i].m, s[i].buf + s[i].got, CAP - 1 - s[i].got);
            if (n <= 0) {
                s[i].closed = 1;
                continue;
            }
            s[i].got += n;
            s[i].bytes += n;
            s[i].buf[s[i].got] = 0;
        }
        if (now_ms() >= end) return;
    }
}

static void clear(struct sess *x) {
    pump(0);
    x->got = 0;
    x->buf[0] = 0;
}

static void say(struct sess *x, const char *line) {
    write(x->m, line, strlen(line));
    write(x->m, "\r", 1);
}

static long wait_for(struct sess *x, const char *want, long since, int ms) {
    long end = now_ms() + ms;
    for (;;) {
        if (strstr(x->buf, want)) return now_ms() - since;
        if (now_ms() >= end || x->closed) return -1;
        pump(20);
    }
}

static long quick(struct sess *x, const char *what, int count) {
    long worst = 0;
    char line[64], want[64];
    for (int i = 1; i <= count; i++) {
        snprintf(line, sizeof line, "echo %c-%s-%d", x->tag, what, i);
        snprintf(want, sizeof want, "\n%c-%s-%d\r\n", x->tag, what, i);
        clear(x);
        long t0 = now_ms();
        say(x, line);
        long t = wait_for(x, want, t0, 5000);
        if (t < 0) return -1;
        if (t > worst) worst = t;
        pump(50);
    }
    return worst;
}

static void shell_on(struct sess *x, int split) {
    x->m = posix_openpt(O_RDWR | O_NOCTTY);
    if (x->m < 0 || grantpt(x->m) != 0 || unlockpt(x->m) != 0 || ptsname_r(x->m, x->name, sizeof x->name) != 0) {
        check(0, "pty for session %c", x->tag);
        return;
    }
    struct winsize w = {24, 200, 0, 0};
    ioctl(x->m, TIOCSWINSZ, &w);
    pid_t pid = fork();
    if (pid == 0) {
        if (split && fork() != 0) _exit(0);
        close(s[0].m);
        if (x == &s[1]) close(s[1].m);
        setsid();
        int t = open(x->name, O_RDWR);
        if (t < 0 || ioctl(t, TIOCSCTTY, 0) != 0) _exit(90);
        dup2(t, 0);
        dup2(t, 1);
        dup2(t, 2);
        if (t > 2) close(t);
        char *argv[] = {"/bin/sh", NULL};
        execv(argv[0], argv);
        _exit(91);
    }
    if (split) {
        waitpid(pid, NULL, 0);
        x->pid = 0;
    } else {
        x->pid = pid;
    }
}

/* Whether a session has a shell answering it. This used to wait for "Type help", which only
   the kernel shell prints: on the stage 3 stick /bin/sh is zsh, so no banner ever arrives and
   the row failed while every step after it passed. The banner still counts, so a Pi run with
   the kernel shell means what it meant. Any output means something is listening on the pty, so
   once anything appears the question gets asked, and the answer is the proof. */
static int session_started(struct sess *x, long t0) {
    char want[32], line[32];
    snprintf(want, sizeof want, "\nstart-%c\r\n", x->tag);
    snprintf(line, sizeof line, "echo start-%c", x->tag);
    long end = now_ms() + 15000, asked = 0;
    while (now_ms() < end && !x->closed) {
        if (wait_for(x, "Type help", t0, 0) >= 0) return 1;
        if (wait_for(x, want, t0, 0) >= 0) return 1;
        if (x->got > 0 && (asked == 0 || now_ms() - asked > 1000)) {
            say(x, line);
            asked = now_ms();
        }
        pump(50);
    }
    return wait_for(x, want, t0, 0) >= 0 || wait_for(x, "Type help", t0, 0) >= 0;
}

static void scenario(const char *mode) {
    struct sess *a = &s[0], *b = &s[1];
    for (int i = 0; i < 2; i++) {
        long t0 = now_ms();
        check(session_started(&s[i], t0), "%s: session %c starts", mode, s[i].tag);
    }
    clear(a);
    clear(b);
    pump(300);

    clear(a);
    long ta = now_ms();
    say(a, "sleep 6; echo a-slept");
    pump(300);
    long worst = quick(b, "sleep", 5);
    check(worst >= 0 && worst < 1000, "%s: b answers while a sleeps (worst %ld ms)", mode, worst);
    clear(b);
    long t0 = now_ms();
    say(b, "sleep 1; echo b-slept");
    long t = wait_for(b, "\nb-slept\r\n", t0, 8000);
    check(t >= 900 && t < 2500, "%s: b sleeps 1 s beside a (%ld ms)", mode, t);
    t = wait_for(a, "\na-slept\r\n", ta, 15000);
    check(t >= 5900 && t < 8000, "%s: a sleeps 6 s (%ld ms)", mode, t);

    pump(200);
    clear(a);
    clear(b);
    ta = now_ms();
    say(a, "sleep 2; echo a-first");
    pump(300);
    long tb = now_ms();
    say(b, "sleep 8; echo b-second");
    t = wait_for(a, "\na-first\r\n", ta, 15000);
    check(t >= 1900 && t < 3500, "%s: a, started first, ends first (%ld ms)", mode, t);
    worst = quick(a, "first", 3);
    check(worst >= 0 && worst < 1000, "%s: a answers while b sleeps (worst %ld ms)", mode, worst);
    t = wait_for(b, "\nb-second\r\n", tb, 15000);
    check(t >= 7900 && t < 10000, "%s: b sleeps 8 s (%ld ms)", mode, t);

    pump(200);
    clear(a);
    say(a, "yes");
    pump(800);
    long before = a->bytes;
    worst = quick(b, "yes", 5);
    long during = a->bytes - before;
    check(worst >= 0 && worst < 1000, "%s: b answers while a runs yes (worst %ld ms)", mode, worst);
    check(during > 0, "%s: a's yes keeps running beside b (%ld bytes meanwhile)", mode, during);
    write(a->m, "\x03", 1);
    pump(300);
    clear(a);
    say(a, "echo a-back");
    check(wait_for(a, "\na-back\r\n", now_ms(), 30000) >= 0, "%s: Ctrl-C stops a's yes", mode);

    pump(200);
    clear(a);
    say(a, "cconc.app spin");
    pump(800);
    worst = quick(b, "spin", 5);
    check(worst >= 0 && worst < 1000, "%s: b answers while a runs a busy program (worst %ld ms)", mode, worst);
    write(a->m, "\x03", 1);
    pump(300);
    clear(a);
    say(a, "echo a-back2");
    check(wait_for(a, "\na-back2\r\n", now_ms(), 10000) >= 0, "%s: Ctrl-C stops a's busy program", mode);

    pump(200);
    say(a, "exit");
    say(b, "exit");
    long end = now_ms() + 10000;
    while ((!a->closed || !b->closed) && now_ms() < end) pump(50);
    for (int i = 0; i < 2; i++) {
        if (s[i].pid > 0) {
            int status = -1;
            for (long e = now_ms() + 5000; now_ms() < e && waitpid(s[i].pid, &status, WNOHANG) == 0;) usleep(20000);
            check(WIFEXITED(status) && WEXITSTATUS(status) == 0, "%s: session %c exits", mode, s[i].tag);
        } else {
            check(s[i].closed, "%s: session %c exits", mode, s[i].tag);
        }
    }
    note("cconc %s: %s", mode, failures ? "FAILED" : "all ok");
}

int main(int argc, char **argv) {
    const char *mode = argc > 1 ? argv[1] : "group";
    if (strcmp(mode, "spin") == 0) {
        volatile unsigned long x = 0;
        for (;;) x++;
    }
    if (strcmp(mode, "split") == 0) {
        int ready[2];
        if (pipe(ready) != 0) return 2;
        pid_t pid = fork();
        if (pid != 0) {
            close(ready[1]);
            char c = 0;
            read(ready[0], &c, 1);
            return c == 'k' ? 0 : 1;
        }
        close(ready[0]);
        setsid();
        report = fopen("/tmp/cconc.out", "w");
        if (!report) _exit(3);
        shell_on(&s[0], 1);
        shell_on(&s[1], 1);
        write(ready[1], "k", 1);
        close(ready[1]);
        scenario(mode);
        fclose(report);
        _exit(failures != 0);
    }
    report = stdout;
    shell_on(&s[0], 0);
    shell_on(&s[1], 0);
    scenario(mode);
    return failures != 0;
}
