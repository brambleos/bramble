#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <signal.h>
#include <spawn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define SELF "/Applications/cposix.app"
#define MOVED 1000000

extern char **environ;
static int failures;
static volatile sig_atomic_t usr1, chld;
static volatile double scratch;
static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t cond = PTHREAD_COND_INITIALIZER;
static long counter;
static int turn;
static __thread int local_value;

static void check(int ok, const char *what) {
    if (ok) {
        printf("%s ok\n", what);
    } else {
        printf("%s FAILED (errno %d %s)\n", what, errno, strerror(errno));
        failures++;
    }
}

static void on_usr1(int sig) {
    for (int i = 0; i < 100; i++) scratch = scratch * 1.5 + i;
    usr1 = sig;
}

static void on_chld(int sig) {
    (void)sig;
    chld++;
}

static int status_of(pid_t pid) {
    int st = -1;
    pid_t got;
    do got = waitpid(pid, &st, 0);
    while (got < 0 && errno == EINTR);
    return got == pid ? st : -1;
}

static void *worker(void *arg) {
    local_value = (int)(long)arg;
    for (int i = 0; i < 20000; i++) {
        pthread_mutex_lock(&lock);
        counter++;
        pthread_mutex_unlock(&lock);
    }
    return (void *)(long)(local_value * 2 + (gettid() != getpid()));
}

static void *pong(void *arg) {
    (void)arg;
    for (int i = 0; i < 100; i++) {
        pthread_mutex_lock(&lock);
        while (turn != 1) pthread_cond_wait(&cond, &lock);
        turn = 0;
        pthread_cond_signal(&cond);
        pthread_mutex_unlock(&lock);
    }
    return NULL;
}

static void *quitter(void *arg) {
    (void)arg;
    exit(9);
}

static void *spinner(void *arg) {
    volatile unsigned long *spin = arg;
    for (;;) (*spin)++;
}

static void thread_test(void) {
    pthread_t t[4];
    int ok = 1;
    for (long k = 0; k < 4; k++) ok &= pthread_create(&t[k], NULL, worker, (void *)(k + 1)) == 0;
    for (long k = 0; k < 4; k++) {
        void *r = NULL;
        ok &= pthread_join(t[k], &r) == 0 && (long)r == (k + 1) * 2 + 1;
    }
    check(ok && counter == 80000, "threads with a mutex");
    check(local_value == 0, "thread-local storage");
    pthread_t p;
    pthread_create(&p, NULL, pong, NULL);
    for (int i = 0; i < 100; i++) {
        pthread_mutex_lock(&lock);
        turn = 1;
        pthread_cond_signal(&cond);
        while (turn != 0) pthread_cond_wait(&cond, &lock);
        pthread_mutex_unlock(&lock);
    }
    check(pthread_join(p, NULL) == 0, "condition variable ping-pong");
    struct timespec ts;
    clock_gettime(CLOCK_REALTIME, &ts);
    ts.tv_nsec += 20000000;
    if (ts.tv_nsec >= 1000000000) {
        ts.tv_sec++;
        ts.tv_nsec -= 1000000000;
    }
    pthread_mutex_lock(&lock);
    int r = pthread_cond_timedwait(&cond, &lock, &ts);
    pthread_mutex_unlock(&lock);
    check(r == ETIMEDOUT, "timed wait");
    pid_t pid = fork();
    if (pid == 0) {
        pthread_t q;
        pthread_create(&q, NULL, quitter, NULL);
        for (;;) pause();
    }
    int st = status_of(pid);
    check(WIFEXITED(st) && WEXITSTATUS(st) == 9, "exit from a thread ends the process");
    pid = fork();
    if (pid == 0) {
        static volatile unsigned long spins[2];
        pthread_t a, b;
        pthread_create(&a, NULL, spinner, (void *)&spins[0]);
        pthread_create(&b, NULL, spinner, (void *)&spins[1]);
        for (;;) pause();
    }
    struct timespec nap = {0, 50000000};
    nanosleep(&nap, NULL);
    kill(pid, SIGTERM);
    st = status_of(pid);
    check(WIFSIGNALED(st) && WTERMSIG(st) == SIGTERM, "kill a process with busy threads");
}

static int exec_child(int argc, char **argv) {
    const char *env = getenv("CPOSIX");
    if (!env || strcmp(env, "from-parent") != 0) return 20;
    if (argc > 2 && (fcntl(atoi(argv[2]), F_GETFD) != -1 || errno != EBADF)) return 21;
    if (getppid() <= 1) return 22;
    return 5;
}

static void ids(void) {
    check(getpid() > 1 && getppid() > 0 && getpgid(0) > 0 && getsid(0) > 0, "process ids");
    check(tcgetpgrp(1) == getpgid(0), "foreground group");
}

static void fork_pipe(void) {
    int p[2];
    if (pipe(p) != 0) return check(0, "fork and pipe");
    pid_t pid = fork();
    if (pid == 0) {
        close(p[0]);
        const char msg[] = "hello from the child";
        write(p[1], msg, sizeof msg - 1);
        _exit(7);
    }
    close(p[1]);
    char buf[64] = {0};
    ssize_t n = 0, got;
    while ((got = read(p[0], buf + n, sizeof buf - 1 - n)) > 0) n += got;
    close(p[0]);
    int st = status_of(pid);
    check(pid > 0 && strcmp(buf, "hello from the child") == 0 && WIFEXITED(st) && WEXITSTATUS(st) == 7, "fork and pipe");
}

static void big_pipe(void) {
    int data[2], back[2];
    if (pipe(data) != 0 || pipe(back) != 0) return check(0, "1 MB through a pipe");
    pid_t pid = fork();
    if (pid == 0) {
        close(data[1]);
        close(back[0]);
        static char buf[4096];
        long total = 0;
        unsigned sum = 0;
        ssize_t got;
        while ((got = read(data[0], buf, sizeof buf)) > 0) {
            for (ssize_t i = 0; i < got; i++) sum = sum * 31 + (unsigned char)buf[i];
            total += got;
        }
        dprintf(back[1], "%ld %u", total, sum);
        _exit(0);
    }
    close(data[0]);
    close(back[1]);
    static char chunk[10007];
    for (size_t i = 0; i < sizeof chunk; i++) chunk[i] = (char)(i * 7);
    long sent = 0;
    unsigned sum = 0;
    while (sent < MOVED) {
        size_t want = sizeof chunk;
        if (want > (size_t)(MOVED - sent)) want = MOVED - sent;
        ssize_t w = write(data[1], chunk, want);
        if (w <= 0) break;
        for (ssize_t i = 0; i < w; i++) sum = sum * 31 + (unsigned char)chunk[i];
        sent += w;
    }
    close(data[1]);
    char reply[64] = {0};
    ssize_t n = 0, got;
    while ((got = read(back[0], reply + n, sizeof reply - 1 - n)) > 0) n += got;
    close(back[0]);
    char want[64];
    snprintf(want, sizeof want, "%ld %u", sent, sum);
    int st = status_of(pid);
    check(sent == MOVED && strcmp(reply, want) == 0 && WIFEXITED(st) && WEXITSTATUS(st) == 0, "1 MB through a pipe");
}

static void exec_test(void) {
    int p[2];
    if (pipe2(p, O_CLOEXEC) != 0) return check(0, "fork and exec");
    pid_t pid = fork();
    if (pid == 0) {
        char fd[16];
        snprintf(fd, sizeof fd, "%d", p[0]);
        char *args[] = {"cposix.app", "exec-child", fd, NULL};
        char *env[] = {"CPOSIX=from-parent", NULL};
        execve(SELF, args, env);
        _exit(99);
    }
    close(p[0]);
    close(p[1]);
    int st = status_of(pid);
    if (!(WIFEXITED(st) && WEXITSTATUS(st) == 5)) printf("exec child status %#x\n", st);
    check(WIFEXITED(st) && WEXITSTATUS(st) == 5, "fork and exec");
    char *args[] = {"none", NULL};
    check(execve("/Applications/none.app", args, environ) == -1 && errno == ENOENT, "exec of a missing file");
}

static void vfork_test(void) {
    pid_t pid = vfork();
    if (pid == 0) {
        char *args[] = {"cposix.app", "spawn-child", NULL};
        execve(SELF, args, environ);
        _exit(98);
    }
    int st = status_of(pid);
    check(pid > 0 && WIFEXITED(st) && WEXITSTATUS(st) == 6, "vfork and exec");
    char *args[] = {"cposix.app", "spawn-child", NULL};
    pid = 0;
    int r = posix_spawn(&pid, SELF, NULL, NULL, args, environ);
    st = r == 0 ? status_of(pid) : -1;
    check(r == 0 && WIFEXITED(st) && WEXITSTATUS(st) == 6, "posix_spawn");
}

static void signal_test(void) {
    struct sigaction sa = {0};
    sa.sa_handler = on_usr1;
    sigaction(SIGUSR1, &sa, NULL);
    volatile double keep = 2.25;
    raise(SIGUSR1);
    check(usr1 == SIGUSR1 && keep == 2.25, "signal handler");
    sigset_t block, old;
    sigemptyset(&block);
    sigaddset(&block, SIGUSR1);
    usr1 = 0;
    sigprocmask(SIG_BLOCK, &block, &old);
    kill(getpid(), SIGUSR1);
    int held = usr1 == 0;
    sigprocmask(SIG_SETMASK, &old, NULL);
    check(held && usr1 == SIGUSR1, "blocked signal waits");
    pid_t pid = fork();
    if (pid == 0) {
        volatile unsigned long spin = 0;
        for (;;) spin++;
    }
    kill(pid, SIGTERM);
    int st = status_of(pid);
    check(WIFSIGNALED(st) && WTERMSIG(st) == SIGTERM, "kill a busy child");
    pid = fork();
    if (pid == 0) {
        for (;;) pause();
    }
    int none = waitpid(pid, &st, WNOHANG);
    kill(pid, SIGKILL);
    st = status_of(pid);
    check(none == 0 && WIFSIGNALED(st) && WTERMSIG(st) == SIGKILL, "kill a sleeping child");
    check(waitpid(-1, &st, WNOHANG) == -1 && errno == ECHILD, "ECHILD with no children");
    sa.sa_handler = on_chld;
    sa.sa_flags = SA_RESTART;
    sigaction(SIGCHLD, &sa, NULL);
    pid = fork();
    if (pid == 0) _exit(0);
    st = status_of(pid);
    signal(SIGCHLD, SIG_DFL);
    check(chld >= 1 && WIFEXITED(st), "SIGCHLD handler");
    int p[2];
    pipe(p);
    close(p[0]);
    signal(SIGPIPE, SIG_IGN);
    check(write(p[1], "x", 1) == -1 && errno == EPIPE, "EPIPE when nobody reads");
    signal(SIGPIPE, SIG_DFL);
    pid = fork();
    if (pid == 0) {
        write(p[1], "x", 1);
        _exit(0);
    }
    close(p[1]);
    st = status_of(pid);
    check(WIFSIGNALED(st) && WTERMSIG(st) == SIGPIPE, "SIGPIPE ends the writer");
    pid = fork();
    if (pid == 0) {
        if (setpgid(0, 0) != 0) _exit(1);
        _exit(getpgid(0) == getpid() ? 0 : 2);
    }
    st = status_of(pid);
    check(WIFEXITED(st) && WEXITSTATUS(st) == 0, "setpgid");
}

static void pair_test(void) {
    check(socket(AF_INET, SOCK_STREAM, 0) == -1 && errno == EACCES, "sockets need the network permission");
    int sv[2];
    if (socketpair(AF_UNIX, SOCK_STREAM, 0, sv) != 0) return check(0, "socketpair between processes");
    pid_t pid = fork();
    if (pid == 0) {
        close(sv[0]);
        char b[8] = {0};
        read(sv[1], b, 4);
        write(sv[1], strcmp(b, "ping") == 0 ? "pong" : "bad!", 4);
        _exit(0);
    }
    close(sv[1]);
    write(sv[0], "ping", 4);
    char b[8] = {0};
    read(sv[0], b, 4);
    status_of(pid);
    close(sv[0]);
    check(strcmp(b, "pong") == 0, "socketpair between processes");
}

static void link_test(const char *home) {
    char sym[512], target[512], hard[512], buf[512];
    snprintf(sym, sizeof sym, "%s/cposix-link", home);
    snprintf(target, sizeof target, "%s/cposix-target.txt", home);
    snprintf(hard, sizeof hard, "%s/cposix-hard.txt", home);
    unlink(sym);
    unlink(target);
    unlink(hard);
    FILE *f = fopen(target, "w");
    if (!f) return check(0, "symlink");
    fputs("linked\n", f);
    fclose(f);
    check(symlink("cposix-target.txt", sym) == 0, "symlink");
    ssize_t n = readlink(sym, buf, sizeof buf);
    check(n == 17 && memcmp(buf, "cposix-target.txt", 17) == 0, "readlink");
    struct stat st;
    check(lstat(sym, &st) == 0 && S_ISLNK(st.st_mode), "lstat sees the link");
    check(stat(sym, &st) == 0 && S_ISREG(st.st_mode) && st.st_size == 7, "stat follows the link");
    int fd = open(sym, O_RDONLY);
    n = fd >= 0 ? read(fd, buf, sizeof buf) : -1;
    if (fd >= 0) close(fd);
    check(n == 7 && memcmp(buf, "linked\n", 7) == 0, "read through the link");
    check(open(sym, O_RDONLY | O_NOFOLLOW) == -1 && errno == ELOOP, "O_NOFOLLOW");
    int r = link(target, hard);
    int ok = r == 0 ? stat(target, &st) == 0 && st.st_nlink == 2 : errno == EPERM;
    check(ok, "hard link");
    unlink(hard);
    unlink(sym);
    unlink(target);
}

static void escape_test(const char *home) {
    char abs[512], rel[512], path[600];
    snprintf(abs, sizeof abs, "%s/cposix-escape", home);
    snprintf(rel, sizeof rel, "%s/cposix-escape-rel", home);
    unlink(abs);
    unlink(rel);
    check(open("/tmp/cposix-secret", O_RDONLY) == -1 && errno == EACCES, "sandbox blocks /tmp");
    symlink("/tmp", abs);
    symlink("../tmp", rel);
    snprintf(path, sizeof path, "%s/cposix-secret", abs);
    check(open(path, O_RDONLY) == -1 && errno == EACCES, "absolute link cannot escape");
    snprintf(path, sizeof path, "%s/cposix-secret", rel);
    check(open(path, O_RDONLY) == -1 && errno == EACCES, "relative link cannot escape");
    snprintf(path, sizeof path, "%s/cposix-new", abs);
    check(open(path, O_WRONLY | O_CREAT, 0644) == -1 && errno == EACCES, "link cannot create outside");
    unlink(abs);
    unlink(rel);
}

int main(int argc, char **argv) {
    if (argc > 1 && strcmp(argv[1], "exec-child") == 0) return exec_child(argc, argv);
    if (argc > 1 && strcmp(argv[1], "spawn-child") == 0) return 6;
    setvbuf(stdout, NULL, _IONBF, 0);
    const char *home = getenv("HOME");
    if (!home) home = "/root";
    ids();
    fork_pipe();
    big_pipe();
    exec_test();
    vfork_test();
    signal_test();
    thread_test();
    pair_test();
    link_test(home);
    escape_test(home);
    if (failures) {
        printf("cposix: %d failed\n", failures);
        return 1;
    }
    printf("cposix ok\n");
    return 0;
}
