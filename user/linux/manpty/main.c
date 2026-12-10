#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/wait.h>
#include <termios.h>
#include <time.h>
#include <unistd.h>

static char seen[262144];
static size_t got;

static long now_ms(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec * 1000 + t.tv_nsec / 1000000;
}

static int pump(int fd, int ms) {
    struct pollfd p = {fd, POLLIN, 0};
    if (poll(&p, 1, ms) <= 0) return 0;
    if (got + 1 >= sizeof seen) return -1;
    ssize_t n = read(fd, seen + got, sizeof seen - 1 - got);
    if (n <= 0) return -1;
    got += n;
    seen[got] = 0;
    return 1;
}

static int wait_for(int fd, const char *want, int ms) {
    long end = now_ms() + ms;
    while (!memmem(seen, got, want, strlen(want))) {
        long left = end - now_ms();
        if (left <= 0 || pump(fd, (int)left) < 0) return 0;
    }
    return 1;
}

static void settle(int fd, int quiet_ms, int max_ms) {
    long end = now_ms() + max_ms;
    while (now_ms() < end) {
        int r = pump(fd, quiet_ms);
        if (r <= 0) return;
    }
}

static int count(const char *want) {
    int n = 0;
    size_t k = strlen(want);
    for (const char *p = seen; (p = memmem(p, got - (p - seen), want, k)); p += k) n++;
    return n;
}

static void show(void) {
    for (size_t i = 0; i < got; i++) {
        unsigned char c = (unsigned char)seen[i];
        if (c == 0x1b) fputs("\\e", stdout);
        else if (c == '\r') continue;
        else if (c == '\n' || (c >= 0x20 && c != 0x7f)) putchar(c);
        else printf("\\x%02x", c);
    }
    putchar('\n');
}

int main(int argc, char **argv) {
    if (argc < 3) {
        fprintf(stderr, "usage: manpty TEXT ARG...\n");
        return 2;
    }
    int m = posix_openpt(O_RDWR | O_NOCTTY);
    char name[64];
    if (m < 0 || grantpt(m) != 0 || unlockpt(m) != 0 || ptsname_r(m, name, sizeof name) != 0) {
        printf("manpty: no pty (%s)\n", strerror(errno));
        return 1;
    }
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
        char *env[] = {"TERM=xterm-256color", "LANG=C.UTF-8", "HOME=/root", "USER=root",
                       "PATH=/bin:/usr/bin:/Packages:/Applications", NULL};
        argv[1] = "man";
        execve("/bin/man", argv + 1, env);
        _exit(91);
    }
    int ok = 1;
    const char *text = argv[1];
    if (!wait_for(m, text, 30000)) {
        printf("manpty: no '%s' on the pty\n", text);
        ok = 0;
    }
    settle(m, 1500, 20000);
    int bold = count("\x1b[1m"), under = count("\x1b[4m"), alt = count("\x1b[?1049h");
    printf("manpty: %d bold, %d underlined, %s screen\n", bold, under, alt ? "alternate" : "main");
    if (bold == 0 || under == 0) ok = 0;
    if (write(m, "q", 1) != 1) ok = 0;
    int status = -1;
    long end = now_ms() + 20000;
    while (now_ms() < end) {
        pid_t r = waitpid(pid, &status, WNOHANG);
        if (r == pid) break;
        pump(m, 100);
    }
    if (!WIFEXITED(status) || WEXITSTATUS(status) != 0) {
        printf("manpty: man did not exit after q (status %d)\n", status);
        ok = 0;
    } else {
        printf("manpty: man exited 0 after q\n");
    }
    if (!ok || getenv("MANPTY_SHOW")) show();
    printf(ok ? "manpty ok\n" : "manpty FAILED\n");
    return ok ? 0 : 1;
}
