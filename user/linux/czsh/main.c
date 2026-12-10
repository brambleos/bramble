#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <signal.h>
#include <spawn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <termios.h>
#include <time.h>
#include <unistd.h>

extern char **environ;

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

static size_t got;
static char seen[65536];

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

static void type(int fd, const char *keys) {
    for (const char *k = keys; *k; k++) {
        write(fd, k, 1);
        usleep(*k == '\x1b' ? 0 : 20000);
    }
}

static void quiet(int fd, int ms) {
    char buf[4096];
    long end = now_ms() + ms;
    for (;;) {
        seen[got] = 0;
        long left = end - now_ms();
        if (left <= 0) return;
        struct pollfd p = {fd, POLLIN, 0};
        if (poll(&p, 1, (int)left) <= 0) continue;
        ssize_t n = read(fd, buf, sizeof buf);
        if (n <= 0) return;
        if (got + n + 1 < sizeof seen) {
            memcpy(seen + got, buf, n);
            got += n;
        }
    }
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

static char *output(const char *cmd) {
    static char buf[4096];
    FILE *p = popen(cmd, "r");
    size_t n = p ? fread(buf, 1, sizeof buf - 1, p) : 0;
    buf[n] = 0;
    int st = p ? pclose(p) : -1;
    if (st != 0) snprintf(buf + n, sizeof buf - n, "[status %d]", st);
    return buf;
}

static void same(const char *cmd, const char *want, const char *what) {
    char *out = output(cmd);
    check(strcmp(out, want) == 0, what);
    if (strcmp(out, want) != 0) printf("  got: %s\n", out);
}

static void posix(void) {
    check(system("if [ \"$(echo yes)\" = yes ]; then exit 3; fi") == 3 << 8, "system() with if and $(...)");
    check(system("f() { return $1; }; f 4") == 4 << 8, "system() with a function");
    same("for i in 1 2 3; do printf %s $i; done; echo", "123\n", "popen() with for");
    same("i=0; while [ $i -lt 4 ]; do i=$((i + 1)); done; echo $i", "4\n", "popen() with while");
    same("case bramble in br*) echo matched;; *) echo no;; esac", "matched\n", "popen() with case");
    same("echo one two | wc -w", "2\n", "popen() piping into a built-in command");
    same("printf 'b\\na\\n' | sort | head -1", "a\n", "popen() through two built-in commands");
    same("cat <<EOF\nhere $((6 * 7))\nEOF", "here 42\n", "popen() with a here-document");
    same("echo $0", "sh\n", "popen() runs sh");
    pid_t pid;
    int st;
    char *argv[] = {"sh", "-c", "exit 5", NULL};
    check(posix_spawn(&pid, "/bin/sh", NULL, NULL, argv, environ) == 0 && waitpid(pid, &st, 0) == pid && WIFEXITED(st) && WEXITSTATUS(st) == 5, "posix_spawn of /bin/sh");
    FILE *f = fopen("/tmp/czsh-script", "w");
    fputs("#!/bin/sh\necho \"script $# [$1] [$2]\"\nexit 6\n", f);
    fclose(f);
    chmod("/tmp/czsh-script", 0755);
    same("/tmp/czsh-script one 'two words'; echo after $?", "script 2 [one] [two words]\nafter 6\n", "#!/bin/sh script with arguments from sh");
    int fds[2];
    pipe(fds);
    pid = fork();
    if (pid == 0) {
        dup2(fds[1], 1);
        close(fds[0]);
        execl("/tmp/czsh-script", "czsh-script", "x", NULL);
        _exit(90);
    }
    close(fds[1]);
    char buf[128] = {0};
    ssize_t n = 0, k;
    while ((k = read(fds[0], buf + n, sizeof buf - 1 - n)) > 0) n += k;
    close(fds[0]);
    check(waitpid(pid, &st, 0) == pid && WIFEXITED(st) && WEXITSTATUS(st) == 6 && strcmp(buf, "script 1 [x] []\n") == 0, "execl of a #!/bin/sh script");
    struct stat s;
    check(stat("/bin/sh", &s) == 0 && S_ISREG(s.st_mode) && s.st_size > 100000 && access("/bin/zsh", X_OK) == 0, "/bin/sh and /bin/zsh are zsh");
    check(kill(getpid(), 0) == 0, "kill with signal 0");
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
        chdir(getenv("HOME"));
        execl("/bin/zsh", "-zsh", (char *)NULL);
        _exit(91);
    }
    *master = m;
    return pid;
}

#define PROMPT "root@bramble ~ # "

static int after(int m, const char *keys, const char *want, int ms) {
    got = 0;
    type(m, keys);
    return expect(m, want, ms);
}

static void interactive(void) {
    unlink("/root/.zsh_history");
    int m;
    pid_t pid = login(&m);
    got = 0;
    check(pid > 0 && expect(m, PROMPT, 15000), "zsh shows the prompt %n@%m %1~ %#");
    check(after(m, "echo $SHELL $0 $HISTSIZE $SAVEHIST ${HISTFILE:t}\r", "/bin/zsh -zsh 2000 1000 .zsh_history", 5000), "a login shell with the history settings");
    check(after(m, "print -r -- ${(q)PATH}\r", "/usr/bin:/bin", 5000), "PATH has /usr/bin and /bin");
    check(after(m, "echo first-entry $((6 * 7))\r", "first-entry 42\r\n", 5000) && expect(m, PROMPT, 5000), "a command runs");
    quiet(m, 300);
    check(after(m, "\x1b[A\r", "first-entry 42\r\n", 5000) && expect(m, PROMPT, 5000), "the up arrow recalls history");
    quiet(m, 300);
    check(after(m, "cho wor\x1b[He\x1b[Fld $((6 * 7))\r", "world 42\r\n", 5000), "Home and End move to the ends of the line");
    quiet(m, 300);
    check(after(m, "echo xabcd $((6 * 7))\x1b[H\x1b[C\x1b[C\x1b[C\x1b[C\x1b[C\x1b[3~\r", "\nabcd 42\r\n", 5000), "the arrow keys move and Delete deletes");
    quiet(m, 300);
    check(after(m, "echo one two\x1b" "b\x1b" "bA\x1b" "fB\x1b[F $((6 * 7))\r", "Aone Btwo 42\r\n", 5000), "Option-left and Option-right move by words");
    quiet(m, 300);
    check(after(m, "echo alpha beta\x1b[1;5DZ\x1b[F $((6 * 7))\r", "alpha Zbeta 42\r\n", 5000), "Ctrl-left moves by a word");
    quiet(m, 300);
    check(after(m, "echo gone word\x1b\x7fkept $((6 * 7))\r", "gone kept 42\r\n", 5000), "Option-Backspace deletes a word");
    quiet(m, 300);
    got = 0;
    type(m, "sleep 30\r");
    quiet(m, 500);
    long t0 = now_ms();
    got = 0;
    type(m, "\x03");
    check(expect(m, PROMPT, 5000) && now_ms() - t0 < 4000, "Ctrl-C stops a built-in command");
    quiet(m, 300);
    got = 0;
    type(m, "czsh.app tick\r");
    check(expect(m, "tick 2", 8000), "a program runs in the foreground");
    t0 = now_ms();
    got = 0;
    type(m, "\x03");
    check(expect(m, PROMPT, 5000) && now_ms() - t0 < 4000, "Ctrl-C stops a program");
    quiet(m, 300);
    got = 0;
    type(m, "czsh.app tick\r");
    expect(m, "tick 2", 8000);
    got = 0;
    type(m, "\x1a");
    check(expect(m, "suspended", 5000) && expect(m, PROMPT, 5000), "Ctrl-Z stops a program");
    quiet(m, 600);
    got = 0;
    quiet(m, 800);
    check(strstr(seen, "tick") == NULL, "nothing runs while it is stopped");
    check(after(m, "jobs\r", "suspended", 5000), "jobs lists the stopped program");
    quiet(m, 300);
    check(after(m, "fg\r", "continued", 5000) && expect(m, "tick", 5000), "fg continues it");
    got = 0;
    type(m, "\x03");
    check(expect(m, PROMPT, 5000), "Ctrl-C after fg");
    quiet(m, 300);
    got = 0;
    type(m, "sleep 3\r");
    quiet(m, 600);
    got = 0;
    type(m, "\x1a");
    check(expect(m, "suspended", 5000) && expect(m, PROMPT, 5000), "Ctrl-Z stops a built-in command");
    quiet(m, 300);
    t0 = now_ms();
    check(after(m, "fg\r", "continued", 5000) && expect(m, PROMPT, 8000) && now_ms() - t0 > 1000, "fg finishes the built-in command");
    quiet(m, 300);
    check(after(m, "czsh.app tick &\r", PROMPT, 5000) && expect(m, "tick 1", 5000), "a background job runs");
    check(after(m, "kill %1; wait; echo waited\r", "waited", 8000), "kill %1 and wait");
    quiet(m, 300);
    check(after(m, "echo $(ls /etc/z* | wc -w) words | cat\r", "\n2 words\r\n", 5000), "$(...) and pipes into built-in commands");
    quiet(m, 300);
    got = 0;
    type(m, "exit\r");
    check(exited(pid, 0, 8000), "exit ends the login shell");
    close(m);
    int fd = open("/root/.zsh_history", O_RDONLY);
    char buf[8192] = {0};
    ssize_t n = fd >= 0 ? read(fd, buf, sizeof buf - 1) : -1;
    if (fd >= 0) close(fd);
    check(n > 0 && strstr(buf, "echo first-entry") && strstr(buf, "\njobs\n"), "~/.zsh_history keeps the commands");
}

static void tick(void) {
    for (int i = 1; i <= 150; i++) {
        printf("tick %d\n", i);
        fflush(stdout);
        usleep(200000);
    }
}

int main(int argc, char **argv) {
    if (argc > 1 && strcmp(argv[1], "tick") == 0) {
        tick();
        return 0;
    }
    if (argc == 1 || strcmp(argv[1], "posix") == 0) posix();
    if (argc == 1 || strcmp(argv[1], "pty") == 0) interactive();
    if (failures == 0) printf("czsh ok\n");
    return failures != 0;
}
