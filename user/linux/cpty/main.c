#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <grp.h>
#include <poll.h>
#include <pty.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/select.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <termios.h>
#include <time.h>
#include <unistd.h>

static int failures;

static void check(int ok, const char *what) {
    if (ok) {
        printf("%s ok\n", what);
    } else {
        printf("%s FAILED (errno %d %s)\n", what, errno, strerror(errno));
        failures++;
    }
    fflush(stdout);
}

static long now_ms(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec * 1000 + t.tv_nsec / 1000000;
}

static int open_pty(int *master, int *slave, char *name, size_t cap) {
    *master = posix_openpt(O_RDWR | O_NOCTTY);
    if (*master < 0 || grantpt(*master) != 0 || unlockpt(*master) != 0) return -1;
    if (ptsname_r(*master, name, cap) != 0) return -1;
    *slave = open(name, O_RDWR | O_NOCTTY);
    return *slave < 0 ? -1 : 0;
}

static size_t got;
static char seen[16384];

static int expect(int fd, const char *want, int ms) {
    long end = now_ms() + ms;
    for (;;) {
        seen[got] = 0;
        if (strstr(seen, want)) return 1;
        long left = end - now_ms();
        if (left <= 0) return 0;
        struct pollfd p = {fd, POLLIN, 0};
        if (poll(&p, 1, (int)left) <= 0) continue;
        if (got + 1 >= sizeof seen) {
            memmove(seen, seen + sizeof seen / 2, sizeof seen / 2);
            got -= sizeof seen / 2;
        }
        ssize_t n = read(fd, seen + got, sizeof seen - 1 - got);
        if (n <= 0) return 0;
        got += n;
    }
}

/* Whether a shell is answering on the pty. The kernel shell greets with "Type help"; zsh, which
   is /bin/sh when the ports are installed, prints only a prompt. So the banner counts, and once
   anything at all has arrived the shell is asked to echo a word back, and that is the proof. */
static int shell_answers(int m) {
    long end = now_ms() + 10000, asked = 0;
    while (now_ms() < end) {
        seen[got] = 0;
        if (strstr(seen, "Type help") || strstr(seen, "\nstart-root\r\n")) return 1;
        if (got > 0 && (asked == 0 || now_ms() - asked > 1000)) {
            write(m, "echo start-$USER\r", 17);
            asked = now_ms();
        }
        struct pollfd p = {m, POLLIN, 0};
        if (poll(&p, 1, 100) <= 0) continue;
        if (got + 1 >= sizeof seen) {
            memmove(seen, seen + sizeof seen / 2, sizeof seen / 2);
            got -= sizeof seen / 2;
        }
        ssize_t n = read(m, seen + got, sizeof seen - 1 - got);
        if (n <= 0) return 0;
        got += n;
    }
    return 0;
}

static pid_t spawn_on(const char *name, int master, int slave, char *const argv[]) {
    pid_t pid = fork();
    if (pid == 0) {
        close(master);
        setsid();
        int s = open(name, O_RDWR);
        close(slave);
        if (s < 0 || ioctl(s, TIOCSCTTY, 0) != 0) _exit(90);
        dup2(s, 0);
        dup2(s, 1);
        dup2(s, 2);
        if (s > 2) close(s);
        execv(argv[0], argv);
        _exit(91);
    }
    close(slave);
    return pid;
}

static int exited(pid_t pid, int code, int ms) {
    long end = now_ms() + ms;
    int status;
    while (now_ms() < end) {
        pid_t r = waitpid(pid, &status, WNOHANG);
        if (r == pid) return WIFEXITED(status) && WEXITSTATUS(status) == code;
        if (r < 0) return 0;
        usleep(10000);
    }
    kill(pid, SIGKILL);
    waitpid(pid, &status, 0);
    return 0;
}

static void devices(void) {
    char buf[64];
    int z = open("/dev/zero", O_RDONLY);
    memset(buf, 7, sizeof buf);
    int zeros = z >= 0 && read(z, buf, sizeof buf) == sizeof buf;
    for (size_t i = 0; zeros && i < sizeof buf; i++) zeros = buf[i] == 0;
    check(zeros, "/dev/zero");
    close(z);
    int r = open("/dev/urandom", O_RDONLY);
    char a[16] = {0}, b[16] = {0};
    check(r >= 0 && read(r, a, 16) == 16 && read(r, b, 16) == 16 && memcmp(a, b, 16) != 0, "/dev/urandom");
    close(r);
    int f = open("/dev/full", O_WRONLY);
    errno = 0;
    check(f >= 0 && write(f, "x", 1) < 0 && errno == ENOSPC, "/dev/full gives ENOSPC");
    close(f);
}

static void drain(int fd) {
    char buf[256];
    struct pollfd p = {fd, POLLIN, 0};
    while (poll(&p, 1, 50) == 1 && (p.revents & POLLIN) && read(fd, buf, sizeof buf) > 0) {
    }
}

static void line_discipline(void) {
    int m, s;
    char name[64], buf[256];
    check(open_pty(&m, &s, name, sizeof name) == 0 && strncmp(name, "/dev/pts/", 9) == 0, "open a pty");
    char *tn = ttyname(s);
    check(isatty(s) && isatty(m) && tn && strcmp(tn, name) == 0, "ttyname");
    struct stat st;
    check(fstat(s, &st) == 0 && S_ISCHR(st.st_mode), "slave is a character device");
    write(m, "hello\n", 6);
    ssize_t n = read(s, buf, sizeof buf);
    check(n == 6 && memcmp(buf, "hello\n", 6) == 0, "canonical line");
    got = 0;
    check(expect(m, "hello\r\n", 1000), "echo with ONLCR");
    write(m, "abx\x7f" "c\n", 6);
    n = read(s, buf, sizeof buf);
    check(n == 4 && memcmp(buf, "abc\n", 4) == 0, "erase");
    write(m, "partial", 7);
    int fl = fcntl(s, F_GETFL);
    fcntl(s, F_SETFL, fl | O_NONBLOCK);
    errno = 0;
    n = read(s, buf, sizeof buf);
    check(n < 0 && errno == EAGAIN, "no line yet gives EAGAIN");
    fcntl(s, F_SETFL, fl);
    write(m, "\n", 1);
    n = read(s, buf, sizeof buf);
    check(n == 8 && memcmp(buf, "partial\n", 8) == 0, "line completes");
    struct termios t;
    tcgetattr(s, &t);
    cfmakeraw(&t);
    check(tcsetattr(s, TCSAFLUSH, &t) == 0, "raw mode");
    drain(m);
    write(m, "xyz", 3);
    n = read(s, buf, sizeof buf);
    check(n == 3 && memcmp(buf, "xyz", 3) == 0, "raw read");
    write(s, "a\nb", 3);
    got = 0;
    check(expect(m, "a\nb", 1000) && !strstr(seen, "\r"), "raw output");
    struct winsize w = {30, 100, 0, 0}, w2 = {0};
    check(ioctl(m, TIOCSWINSZ, &w) == 0 && ioctl(s, TIOCGWINSZ, &w2) == 0 && w2.ws_row == 30 && w2.ws_col == 100, "window size");
    fd_set rs;
    FD_ZERO(&rs);
    FD_SET(m, &rs);
    struct timeval tv = {0, 50000};
    long t0 = now_ms();
    int r = select(m + 1, &rs, NULL, NULL, &tv);
    check(r == 0 && now_ms() - t0 >= 40, "select times out");
    write(s, "q", 1);
    FD_ZERO(&rs);
    FD_SET(m, &rs);
    tv.tv_sec = 1;
    tv.tv_usec = 0;
    r = select(m + 1, &rs, NULL, NULL, &tv);
    check(r == 1 && FD_ISSET(m, &rs) && read(m, buf, 1) == 1 && buf[0] == 'q', "select sees data");
    int m2 = -1, s2 = -1;
    struct winsize w3 = {24, 80, 0, 0}, w4 = {0};
    check(openpty(&m2, &s2, NULL, NULL, &w3) == 0 && ioctl(m2, TIOCGWINSZ, &w4) == 0 && w4.ws_col == 80, "openpty");
    close(m2);
    close(s2);
    close(s);
    struct pollfd p = {m, POLLIN, 0};
    errno = 0;
    check(poll(&p, 1, 1000) == 1 && (p.revents & POLLHUP) && read(m, buf, 1) < 0 && errno == EIO, "master sees hangup");
    close(m);
}

static void credentials(void) {
    uid_t r, e, s;
    check(getresuid(&r, &e, &s) == 0 && r == 0 && e == 0 && s == 0, "getresuid");
    int fd = open("/etc/shadow", O_RDONLY);
    char buf[512] = {0};
    check(fd >= 0 && read(fd, buf, sizeof buf - 1) > 0 && strstr(buf, "root:$6$"), "/etc/shadow with the accounts permission");
    close(fd);
    pid_t pid = fork();
    if (pid == 0) {
        gid_t g = 1000;
        if (setgroups(1, &g) != 0 || setresgid(1000, 1000, 1000) != 0 || setresuid(1000, 1000, 1000) != 0) _exit(1);
        if (getuid() != 1000 || geteuid() != 1000 || getgid() != 1000) _exit(2);
        gid_t list[4];
        if (getgroups(4, list) != 1 || list[0] != 1000) _exit(3);
        errno = 0;
        if (setuid(0) == 0 || errno != EPERM) _exit(4);
        _exit(0);
    }
    check(exited(pid, 0, 5000), "drop to another user");
}

static void shells(void) {
    int m, s;
    char name[64];
    if (open_pty(&m, &s, name, sizeof name) != 0) {
        check(0, "pty for the shell");
        return;
    }
    char *once[] = {"/bin/sh", "-c", "echo shell-$USER", NULL};
    pid_t pid = spawn_on(name, m, s, once);
    got = 0;
    check(expect(m, "shell-root\r\n", 5000), "sh -c on a pty");
    check(exited(pid, 0, 5000), "sh -c exits");
    close(m);

    if (open_pty(&m, &s, name, sizeof name) != 0) return;
    struct winsize w = {33, 111, 0, 0};
    ioctl(m, TIOCSWINSZ, &w);
    char *login[] = {"/bin/sh", NULL};
    pid = spawn_on(name, m, s, login);
    got = 0;
    check(shell_answers(m), "interactive shell starts");
    write(m, "echo inter-$USER\r", 17);
    check(expect(m, "inter-root", 5000), "interactive command");
    write(m, "sleep 20\r", 9);
    usleep(300000);
    long t0 = now_ms();
    write(m, "\x03", 1);
    write(m, "echo after-$USER\r", 17);
    got = 0;
    check(expect(m, "after-root", 5000) && now_ms() - t0 < 4000, "Ctrl-C stops a command");
    /* What is typed while a command runs is for the shell after it, however long that was before. */
    write(m, "sleep 1\r", 8);
    usleep(400000);
    write(m, "echo ahead-$USER\r", 17);
    got = 0;
    check(expect(m, "ahead-root", 5000), "text typed during a command");
    write(m, "\x04", 1);
    check(exited(pid, 0, 5000), "Ctrl-D ends the shell");
    close(m);

    int fds[2];
    pipe(fds);
    pid = fork();
    if (pid == 0) {
        close(fds[0]);
        dup2(fds[1], 1);
        execl("/bin/echo", "echo", "it's", "ok", NULL);
        _exit(91);
    }
    close(fds[1]);
    char buf[64] = {0};
    ssize_t n = 0, k;
    while ((k = read(fds[0], buf + n, sizeof buf - 1 - n)) > 0) n += k;
    close(fds[0]);
    check(strcmp(buf, "it's ok\n") == 0 && exited(pid, 0, 5000), "exec of a shell command");
    FILE *p = popen("echo popen-$USER", "r");
    char line[64] = {0};
    check(p && fgets(line, sizeof line, p) && strcmp(line, "popen-root\n") == 0 && pclose(p) == 0, "popen");
}

int main(void) {
    devices();
    line_discipline();
    credentials();
    shells();
    if (failures == 0) printf("cpty ok\n");
    return failures != 0;
}
