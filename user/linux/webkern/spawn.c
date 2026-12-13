#include "common.h"

#include <spawn.h>
#include <sys/prctl.h>

#ifndef CLOSE_RANGE_UNSHARE
#define CLOSE_RANGE_UNSHARE (1U << 1)
#endif
#ifndef CLOSE_RANGE_CLOEXEC
#define CLOSE_RANGE_CLOEXEC (1U << 2)
#endif
#ifndef P_PIDFD
#define P_PIDFD 3
#endif

extern char **environ;

static int close_range_(unsigned first, unsigned last, unsigned flags) {
    return (int)syscall(SYS_close_range, first, last, flags);
}

static int open_above(int from) {
    for (int fd = from; fd < 1024; fd++)
        if (valid_fd(fd)) return fd;
    return -1;
}

int child_spawn(int argc, char **argv) {
    if (argc < 2) return 30;
    const char *mode = argv[1];
    if (strcmp(mode, "fds") == 0) {
        char a[8] = {0}, b[8] = {0}, in[8] = {0};
        int ok = read(3, a, 5) == 5 && strcmp(a, "three") == 0;
        ok = ok && read(4, b, 4) == 4 && strcmp(b, "four") == 0;
        ok = ok && read(0, in, 2) == 2 && strcmp(in, "in") == 0;
        int extra = open_above(5);
        printf("fds %s extra %d\n", ok ? "ok" : "bad", extra);
        return ok && extra < 0 ? 0 : 31;
    }
    if (strcmp(mode, "closed") == 0) {
        int extra = open_above(3);
        printf("closed extra %d\n", extra);
        return extra < 0 ? 0 : 32;
    }
    if (strcmp(mode, "env") == 0) {
        const char *v = getenv("WK_VAR");
        printf("env %s argv %s\n", v ? v : "(none)", argc > 2 ? argv[2] : "(none)");
        return v && strcmp(v, "yes") == 0 ? 0 : 33;
    }
    if (strcmp(mode, "exit") == 0) return argc > 2 ? atoi(argv[2]) : 0;
    if (strcmp(mode, "comm") == 0) {
        char buf[64] = {0};
        read_file("/proc/self/comm", buf, sizeof buf);
        printf("comm %s", buf);
        return 0;
    }
    return 34;
}

static int collect(int fd, char *out, size_t size) {
    size_t got = 0;
    ssize_t n;
    while (got + 1 < size && (n = read(fd, out + got, size - 1 - got)) > 0) got += n;
    out[got] = 0;
    return (int)got;
}

static int status_of(pid_t pid) {
    int st = -1;
    while (waitpid(pid, &st, 0) < 0 && errno == EINTR) {}
    return st;
}

static void make_source(int fd_at, const char *text) {
    int p[2];
    pipe(p);
    write(p[1], text, strlen(text));
    close(p[1]);
    if (p[0] != fd_at) {
        dup2(p[0], fd_at);
        close(p[0]);
    }
}

static void spawning(void) {
    int out[2], in[2];
    pipe2(out, O_CLOEXEC);
    pipe2(in, O_CLOEXEC);
    write(in[1], "in", 2);
    close(in[1]);
    make_source(40, "three");
    make_source(41, "four");
    fcntl(40, F_SETFD, FD_CLOEXEC);
    fcntl(41, F_SETFD, FD_CLOEXEC);
    int stray = open("/dev/null", O_RDONLY);
    posix_spawn_file_actions_t fa;
    posix_spawn_file_actions_init(&fa);
    posix_spawn_file_actions_adddup2(&fa, in[0], 0);
    posix_spawn_file_actions_adddup2(&fa, out[1], 1);
    posix_spawn_file_actions_adddup2(&fa, 40, 3);
    posix_spawn_file_actions_adddup2(&fa, 41, 4);
    posix_spawn_file_actions_addclose(&fa, stray);
    posix_spawnattr_t at;
    posix_spawnattr_init(&at);
    sigset_t none, all;
    sigemptyset(&none);
    sigfillset(&all);
    posix_spawnattr_setsigmask(&at, &none);
    posix_spawnattr_setsigdefault(&at, &all);
    posix_spawnattr_setflags(&at, POSIX_SPAWN_SETSIGMASK | POSIX_SPAWN_SETSIGDEF);
    pid_t pid = -1;
    char *args[] = { "webkern", "child", "spawn", "fds", NULL };
    int r = posix_spawn(&pid, self_path, &fa, &at, args, environ);
    check(r == 0 && pid > 0, "posix_spawn with dup2 file actions (%d)", r);
    close(out[1]);
    char text[256];
    collect(out[0], text, sizeof text);
    int st = status_of(pid);
    check(WIFEXITED(st) && WEXITSTATUS(st) == 0, "the spawned child finds stdin, fd 3 and fd 4 mapped and nothing else open (%s)", text);
    close(out[0]);
    close(in[0]);
    close(stray);
    posix_spawn_file_actions_destroy(&fa);
    char *bad[] = { "nothing", NULL };
    r = posix_spawn(&pid, "/no/such/program", NULL, NULL, bad, environ);
    if (r == 0) {
        st = status_of(pid);
        r = WIFEXITED(st) && WEXITSTATUS(st) == 127 ? ENOENT : -1;
    }
    check(r == ENOENT, "posix_spawn of a missing program reports ENOENT (%d)", r);
    char *tru[] = { "true", NULL };
    r = posix_spawnp(&pid, "true", NULL, NULL, tru, environ);
    st = r == 0 ? status_of(pid) : -1;
    check(r == 0 && WIFEXITED(st) && WEXITSTATUS(st) == 0, "posix_spawnp finds true on PATH (%d, status %#x)", r, st);
    posix_spawnattr_destroy(&at);
}

static void forking(void) {
    make_source(4, "three");
    make_source(3, "four");
    int out[2];
    pipe2(out, O_CLOEXEC);
    int in[2];
    pipe(in);
    write(in[1], "in", 2);
    close(in[1]);
    pid_t pid = fork();
    if (pid == 0) {
        int a = fcntl(4, F_DUPFD_CLOEXEC, 50);
        int b = fcntl(3, F_DUPFD_CLOEXEC, 50);
        dup2(a, 3);
        dup2(b, 4);
        dup2(in[0], 0);
        dup2(out[1], 1);
        close_range_(5, ~0U, 0);
        execl(self_path, "webkern", "child", "spawn", "fds", (char *)NULL);
        _exit(127);
    }
    close(out[1]);
    close(in[0]);
    close(3);
    close(4);
    char text[256];
    collect(out[0], text, sizeof text);
    int st = status_of(pid);
    check(WIFEXITED(st) && WEXITSTATUS(st) == 0, "fork, swap fds 3 and 4 with F_DUPFD_CLOEXEC and dup2, close_range(5, ~0U, 0), exec (%s)", text);
    close(out[0]);

    pipe2(out, 0);
    int extra = open("/dev/null", O_RDONLY);
    pid = fork();
    if (pid == 0) {
        dup2(out[1], 1);
        if (close_range_(3, ~0U, CLOSE_RANGE_CLOEXEC) != 0) _exit(40);
        if (!valid_fd(extra) || !cloexec(extra)) _exit(41);
        execl(self_path, "webkern", "child", "spawn", "closed", (char *)NULL);
        _exit(127);
    }
    close(out[1]);
    collect(out[0], text, sizeof text);
    st = status_of(pid);
    check(WIFEXITED(st) && WEXITSTATUS(st) == 0, "close_range(3, ~0U, CLOSE_RANGE_CLOEXEC) leaves fds open until exec closes them (%s, status %#x)", text, st);
    close(out[0]);

    int fds[6];
    for (int i = 0; i < 6; i++) fds[i] = open("/dev/null", O_RDONLY);
    check(close_range_(fds[1], fds[3], 0) == 0 && valid_fd(fds[0]) && !valid_fd(fds[1]) && !valid_fd(fds[3]) && valid_fd(fds[4]), "close_range closes exactly the range given");
    errno = 0;
    check(close_range_(10, 5, 0) < 0 && errno == EINVAL, "close_range with first > last gives EINVAL");
    errno = 0;
    check(close_range_(fds[4], fds[5], 0x80) < 0 && errno == EINVAL, "close_range with an unknown flag gives EINVAL");
    check(close_range_(fds[4], fds[5], CLOSE_RANGE_UNSHARE) == 0 && !valid_fd(fds[4]), "close_range with CLOSE_RANGE_UNSHARE");
    close(fds[0]);
    close(extra);

    DIR *d = opendir("/proc/self/fd");
    int listed = 0, real = 0;
    if (d) {
        struct dirent *e;
        while ((e = readdir(d))) {
            if (e->d_name[0] == '.') continue;
            int fd = atoi(e->d_name);
            listed++;
            if (fd == dirfd(d) || valid_fd(fd)) real++;
        }
        closedir(d);
    }
    int open_now = 0;
    for (int fd = 0; fd < 1024; fd++) open_now += valid_fd(fd);
    check(d && listed == real && listed == open_now + 1, "/proc/self/fd lists the open fds, as glib's fdwalk fallback needs (%d listed, %d open)", listed, open_now);
}

static void names(void) {
    char name[32] = {0}, buf[64];
    check(prctl(PR_SET_NAME, "wk-main", 0, 0, 0) == 0, "prctl PR_SET_NAME");
    check(prctl(PR_GET_NAME, name, 0, 0, 0) == 0 && strcmp(name, "wk-main") == 0, "PR_GET_NAME returns it (%s)", name);
    read_file("/proc/self/comm", buf, sizeof buf);
    check(strcmp(buf, "wk-main\n") == 0, "/proc/self/comm shows it (%s)", buf);
    snprintf(buf, sizeof buf, "/proc/self/task/%d/comm", tid());
    char tb[64] = {0};
    read_file(buf, tb, sizeof tb);
    check(strcmp(tb, "wk-main\n") == 0, "/proc/self/task/TID/comm shows it");
    prctl(PR_SET_NAME, "a-name-longer-than-fifteen", 0, 0, 0);
    prctl(PR_GET_NAME, name, 0, 0, 0);
    check(strcmp(name, "a-name-longer-t") == 0, "a long name is cut to 15 bytes (%s)", name);
}

static atomic_int idle_go;
static pid_t idle_tid;

static void *idle(void *arg) {
    (void)arg;
    idle_tid = tid();
    while (!atomic_load(&idle_go)) sleep_ms(1);
    char name[32] = {0};
    prctl(PR_GET_NAME, name, 0, 0, 0);
    return strcmp(name, "wk-worker") == 0 ? (void *)1 : NULL;
}

static void thread_names(void) {
    pthread_t t;
    atomic_store(&idle_go, 0);
    pthread_create(&t, NULL, idle, NULL);
    sleep_ms(10);
    check(pthread_setname_np(t, "wk-worker") == 0, "pthread_setname_np on another thread (through /proc/self/task/TID/comm)");
    char name[32] = {0};
    check(pthread_getname_np(t, name, sizeof name) == 0 && strcmp(name, "wk-worker") == 0, "pthread_getname_np reads it back (%s)", name);
    atomic_store(&idle_go, 1);
    void *r = NULL;
    pthread_join(t, &r);
    check(r != NULL, "the thread itself sees the new name");
}

static void pdeathsig(void) {
    int alive[2], ready[2];
    pipe(alive);
    pipe(ready);
    pid_t mid = fork();
    if (mid == 0) {
        pid_t kid = fork();
        if (kid == 0) {
            close(alive[0]);
            close(ready[0]);
            if (prctl(PR_SET_PDEATHSIG, SIGKILL, 0, 0, 0) != 0) _exit(50);
            int sig = 0;
            prctl(PR_GET_PDEATHSIG, &sig, 0, 0, 0);
            write(ready[1], sig == SIGKILL ? "k" : "?", 1);
            sleep_ms(5000);
            write(alive[1], "still alive", 11);
            _exit(0);
        }
        char c = 0;
        read(ready[0], &c, 1);
        _exit(c == 'k' ? 0 : 1);
    }
    close(alive[1]);
    int st = status_of(mid);
    check(WIFEXITED(st) && WEXITSTATUS(st) == 0, "PR_GET_PDEATHSIG returns what PR_SET_PDEATHSIG set");
    long t0 = now_ms();
    char buf[16];
    ssize_t n = read(alive[0], buf, sizeof buf);
    long el = now_ms() - t0;
    check(n == 0 && el < 3000, "a PR_SET_PDEATHSIG SIGKILL child dies when its parent exits (%ld ms, read %zd)", el, n);
    close(alive[0]);
    close(ready[0]);
    close(ready[1]);
}

static pid_t outliving;
static int outliving_pipe[2];

static void *forker(void *arg) {
    (void)arg;
    outliving = fork();
    if (outliving == 0) {
        sleep_ms(200);
        write(outliving_pipe[1], "late", 4);
        _exit(9);
    }
    return NULL;
}

static void outlives(void) {
    pipe(outliving_pipe);
    pthread_t t;
    pthread_create(&t, NULL, forker, NULL);
    pthread_join(t, NULL);
    close(outliving_pipe[1]);
    char buf[8] = {0};
    check(read(outliving_pipe[0], buf, 4) == 4 && strcmp(buf, "late") == 0, "a child forked by a thread keeps running after that thread exits");
    int st = status_of(outliving);
    check(WIFEXITED(st) && WEXITSTATUS(st) == 9, "the main thread reaps it (status %#x)", st);
    close(outliving_pipe[0]);
}

static volatile sig_atomic_t chld;

static void on_chld(int sig) {
    (void)sig;
    chld++;
}

static atomic_int spin_stop;

static void *spinner(void *arg) {
    (void)arg;
    volatile unsigned long x = 0;
    while (!atomic_load(&spin_stop)) x++;
    return NULL;
}

static void waiting(void) {
    int p[2];
    check(pipe2(p, O_CLOEXEC | O_NONBLOCK) == 0 && cloexec(p[0]) && cloexec(p[1]) && (fcntl(p[0], F_GETFL) & O_NONBLOCK), "pipe2 O_CLOEXEC|O_NONBLOCK");
    close(p[0]);
    close(p[1]);
    signal(SIGCHLD, on_chld);
    chld = 0;
    pid_t a = fork();
    if (a == 0) {
        sleep_ms(100);
        _exit(42);
    }
    int st = 0;
    check(waitpid(a, &st, WNOHANG) == 0, "WNOHANG returns 0 while the child runs");
    check(waitpid(-1, &st, 0) == a && WIFEXITED(st) && WEXITSTATUS(st) == 42, "waitpid(-1) reaps the exit status 42");
    sleep_ms(10);
    check(chld >= 1, "SIGCHLD arrived");
    pid_t b = fork();
    if (b == 0) {
        for (;;) pause();
    }
    kill(b, SIGKILL);
    st = status_of(b);
    check(WIFSIGNALED(st) && WTERMSIG(st) == SIGKILL, "a killed child reports WIFSIGNALED SIGKILL");
    errno = 0;
    check(waitpid(-1, &st, WNOHANG) < 0 && errno == ECHILD, "ECHILD when no children are left");

    pid_t v = vfork();
    if (v == 0) {
        execl(self_path, "webkern", "child", "spawn", "exit", "7", (char *)NULL);
        _exit(127);
    }
    st = status_of(v);
    check(WIFEXITED(st) && WEXITSTATUS(st) == 7, "vfork and exec (status %#x)", st);

    pthread_t ts[8];
    atomic_store(&spin_stop, 0);
    for (int i = 0; i < 8; i++) pthread_create(&ts[i], NULL, spinner, NULL);
    int out[2];
    pipe2(out, O_CLOEXEC);
    long t0 = now_ms();
    pid_t f = fork();
    if (f == 0) {
        dup2(out[1], 1);
        setenv("WK_VAR", "yes", 1);
        execl(self_path, "webkern", "child", "spawn", "env", "argument", (char *)NULL);
        _exit(127);
    }
    close(out[1]);
    char text[128];
    collect(out[0], text, sizeof text);
    st = status_of(f);
    atomic_store(&spin_stop, 1);
    for (int i = 0; i < 8; i++) pthread_join(ts[i], NULL);
    check(WIFEXITED(st) && WEXITSTATUS(st) == 0 && strstr(text, "argv argument"), "fork and exec beside 8 busy threads keeps env and argv (%s, %ld ms)", text, now_ms() - t0);
    close(out[0]);
    signal(SIGCHLD, SIG_DFL);

    int pfd = (int)syscall(SYS_pidfd_open, getpid(), 0);
    if (pfd < 0) {
        check(errno == ENOSYS, "pidfd_open fails with ENOSYS, so glib falls back to SIGCHLD (errno %d)", errno);
        return;
    }
    close(pfd);
    pid_t c = fork();
    if (c == 0) {
        sleep_ms(50);
        _exit(3);
    }
    pfd = (int)syscall(SYS_pidfd_open, c, 0);
    struct pollfd pf = { pfd, POLLIN, 0 };
    check(poll(&pf, 1, 5000) == 1, "a pidfd polls readable when the child exits");
    siginfo_t si = {0};
    check(waitid(P_PIDFD, pfd, &si, WEXITED) == 0 && si.si_pid == c && si.si_status == 3, "waitid(P_PIDFD) reaps it");
    close(pfd);
}

static void *bad_thread(void *arg) {
    (void)arg;
    sleep_ms(20);
#if defined(__aarch64__)
    unsigned long v;
    __asm__ volatile("mrs %0, midr_el1" : "=r"(v));
    return (void *)v;
#else
    // an illegal instruction, the x86 form of the arm64 undefined EL1 read
    __asm__ volatile("ud2");
    for (;;) pause();
    return 0;
#endif
}

static void thread_crash(void) {
    int p[2];
    if (pipe(p) != 0) return;
    pid_t pid = fork();
    if (pid == 0) {
        close(p[0]);
        pthread_t t;
        pthread_create(&t, NULL, bad_thread, NULL);
        for (;;) pause();
    }
    close(p[1]);
    int status = -1, waited = 0;
    for (int k = 0; k < 1000 && !waited; k++) {
        waited = waitpid(pid, &status, WNOHANG) == pid;
        if (!waited) sleep_ms(10);
    }
    char c;
    ssize_t n = waited ? read(p[0], &c, 1) : -1;
    check(waited && WIFSIGNALED(status) && WTERMSIG(status) == SIGILL && n == 0, "a crash in one thread ends the whole process, its parent sees SIGILL and its pipes close (status %#x, read %zd)", status, n);
    if (!waited) kill(pid, SIGKILL), waitpid(pid, &status, 0);
    close(p[0]);
}

static void shell_socket(void) {
    int sv[2];
    if (socketpair(AF_UNIX, SOCK_STREAM, 0, sv) != 0) return;
    pid_t pid = fork();
    if (pid == 0) {
        dup2(sv[1], 0);
        dup2(sv[1], 1);
        close(sv[0]);
        close(sv[1]);
        execl("/bin/sh", "sh", "-c", "cat; echo end", (char *)NULL);
        _exit(127);
    }
    close(sv[1]);
    ssize_t w = write(sv[0], "abc\n", 4);
    shutdown(sv[0], SHUT_WR);
    char out[64];
    collect(sv[0], out, sizeof out);
    int st = status_of(pid);
    check(w == 4 && strcmp(out, "abc\nend\n") == 0 && WIFEXITED(st) && WEXITSTATUS(st) == 0, "/bin/sh -c reads and writes a socketpair as its stdin and stdout, as node's child_process does (%s, status %#x)", out, st);
    close(sv[0]);
}

void test_spawn(void) {
    thread_crash();
    shell_socket();
    spawning();
    forking();
    names();
    thread_names();
    pdeathsig();
    outlives();
    waiting();
}
