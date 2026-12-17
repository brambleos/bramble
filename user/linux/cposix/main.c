#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <signal.h>
#include <spawn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/eventfd.h>
#include <sys/file.h>
#include <sys/mman.h>
#include <sys/timerfd.h>
#include <sys/resource.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/time.h>
#include <sys/un.h>
#include <sys/sysinfo.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>
#include <dirent.h>

#define SELF "/Applications/cposix.app"
#define MOVED 1000000

/* Bramble's own call, not a Linux number: src/syscall.rs:417 maps 1024 to Call::BrambleRun
   on both architectures, so nothing arch-specific hides here. Named because
   <sys/syscall.h> has no name for it and a bare 1024 in a file full of SYS_ names
   reads like a number somebody forgot to name. */
#define SYS_BRAMBLE_RUN 1024

extern char **environ;
static int failures;
static volatile sig_atomic_t usr1, chld;
static volatile double scratch;
static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t cond = PTHREAD_COND_INITIALIZER;
static long counter;
static int turn;
static __thread int local_value;

/* Which call of a chained check was attempted last. `&&` short-circuits, so the term that
   fails is the one whose name is left in `step`: one verdict line over four system calls
   then says which of the four it died on, instead of blaming an errno an earlier step left
   behind. */
static const char *step;

static const char *step_at(const char *name) {
    step = name;
    return name;
}

#define STEP(name, expr) (step_at(name), (expr))

static void check(int ok, const char *what) {
    if (ok) {
        printf("%s ok\n", what);
    } else {
        printf("%s FAILED (errno %d %s)%s%s\n", what, errno, strerror(errno),
               step ? " at " : "", step ? step : "");
        failures++;
    }
    step = 0;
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
    check(STEP("getpid", getpid() > 1) && STEP("getppid", getppid() > 0)
          && STEP("getpgid", getpgid(0) > 0) && STEP("getsid", getsid(0) > 0), "process ids");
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

static volatile int vfork_mark;

static void vfork_test(void) {
    vfork_mark = 0;
    pid_t pid = vfork();
    if (pid == 0) {
        vfork_mark = 7;
        char *args[] = {"cposix.app", "spawn-child", NULL};
        execve(SELF, args, environ);
        _exit(98);
    }
    int st = status_of(pid);
    check(pid > 0 && WIFEXITED(st) && WEXITSTATUS(st) == 6, "vfork and exec");
    check(vfork_mark == 7, "vfork child shares memory");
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
    pid_t sh = fork();
    if (sh == 0) {
        execl("/bin/sh", "sh", "-c", "true", (char *)NULL);
        _exit(errno == EACCES ? 0 : 1);
    }
    int shs = -1;
    waitpid(sh, &shs, 0);
    char out[16];
    errno = 0;
    long ran = syscall(SYS_BRAMBLE_RUN, "ls", 2L, out, 16L, 0L);
    check(STEP("the shell child", WIFEXITED(shs) && WEXITSTATUS(shs) == 0)
          && STEP("run_command refused", ran == -1 && errno == EPERM),
          "the shell needs the shell permission");
    errno = 0;
    check(open("/etc/shadow", O_RDONLY) == -1 && errno == EACCES, "/etc/shadow needs the accounts permission");
    struct sysinfo si;
    memset(&si, 0xff, sizeof si);
    errno = 0;
    check(STEP("sysinfo", sysinfo(&si) == 0) && STEP("mem_unit", si.mem_unit == 1)
          && STEP("totalram", si.totalram > (16UL << 20))
          && STEP("freeram", si.freeram <= si.totalram)
          && STEP("procs", si.procs >= 1) && STEP("uptime", si.uptime < (1L << 40))
          && STEP("sysconf(_SC_PHYS_PAGES)", sysconf(_SC_PHYS_PAGES) > 4096), "sysinfo");
    errno = 0;
    int tf = STEP("open /tmp/cposix-tmp", open("/tmp/cposix-tmp", O_CREAT | O_RDWR | O_TRUNC, 0600));
    check(STEP("write", tf >= 0 && write(tf, "t", 1) == 1) && STEP("close", close(tf) == 0)
          && STEP("unlink", unlink("/tmp/cposix-tmp") == 0), "a file in /tmp");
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
    check(open("/srv/cposix-secret", O_RDONLY) == -1 && errno == EACCES, "sandbox blocks other folders");
    symlink("/srv", abs);
    symlink("../srv", rel);
    snprintf(path, sizeof path, "%s/cposix-secret", abs);
    check(open(path, O_RDONLY) == -1 && errno == EACCES, "absolute link cannot escape");
    snprintf(path, sizeof path, "%s/cposix-secret", rel);
    check(open(path, O_RDONLY) == -1 && errno == EACCES, "relative link cannot escape");
    snprintf(path, sizeof path, "%s/cposix-new", abs);
    check(open(path, O_WRONLY | O_CREAT, 0644) == -1 && errno == EACCES, "link cannot create outside");
    unlink(abs);
    unlink(rel);
}

static int child_lock(const char *path, short type, off_t start, off_t len) {
    int fd = open(path, O_RDWR);
    if (fd < 0) return -2;
    struct flock fl = {.l_type = type, .l_whence = SEEK_SET, .l_start = start, .l_len = len};
    int r = fcntl(fd, F_SETLK, &fl);
    int e = errno;
    close(fd);
    errno = e;
    return r;
}

static int child_status(int (*body)(const char *), const char *arg) {
    pid_t pid = fork();
    if (pid == 0) _exit(body(arg));
    int st = status_of(pid);
    return WIFEXITED(st) ? WEXITSTATUS(st) : 100;
}

static int blocked_by_parent(const char *path) {
    if (child_lock(path, F_WRLCK, 5, 1) != -1 || errno != EAGAIN) return 1;
    int fd = open(path, O_RDWR);
    struct flock fl = {.l_type = F_WRLCK, .l_whence = SEEK_SET, .l_start = 0, .l_len = 0};
    if (fcntl(fd, F_GETLK, &fl) != 0 || fl.l_type != F_WRLCK || fl.l_pid != getppid() || fl.l_start != 0 || fl.l_len != 10) return 2;
    if (child_lock(path, F_WRLCK, 20, 10) != 0) return 3;
    if (child_lock(path, F_RDLCK, 0, 1) != -1) return 4;
    return 0;
}

static int lock_free(const char *path) {
    return child_lock(path, F_WRLCK, 0, 0) == 0 ? 0 : 1;
}

static int flock_busy(const char *path) {
    int fd = open(path, O_RDONLY);
    return flock(fd, LOCK_EX | LOCK_NB) == -1 && errno == EWOULDBLOCK ? 0 : 1;
}

static int flock_free(const char *path) {
    int fd = open(path, O_RDONLY);
    return flock(fd, LOCK_SH | LOCK_NB) == 0 ? 0 : 1;
}

static int fifo_writer(const char *path) {
    int fd = open(path, O_WRONLY);
    return fd >= 0 && write(fd, "fifo", 4) == 4 ? 0 : 1;
}

static int unix_client(const char *path) {
    int s = socket(AF_UNIX, SOCK_STREAM, 0);
    struct sockaddr_un a = {.sun_family = AF_UNIX};
    strncpy(a.sun_path, path, sizeof a.sun_path - 1);
    if (connect(s, (struct sockaddr *)&a, sizeof a) != 0) return 1;
    if (write(s, "hello", 5) != 5) return 2;
    char b[8] = {0};
    if (read(s, b, 5) != 5 || strcmp(b, "world") != 0) return 3;
    return 0;
}

static int send_fd(const char *path) {
    int sock = atoi(path);
    int fd = open("/tmp/cposix-rights", O_RDONLY);
    char data = 'r';
    struct iovec iov = {.iov_base = &data, .iov_len = 1};
    union {
        struct cmsghdr h;
        char buf[CMSG_SPACE(sizeof(int))];
    } u;
    memset(&u, 0, sizeof u);
    struct msghdr m = {.msg_iov = &iov, .msg_iovlen = 1, .msg_control = u.buf, .msg_controllen = sizeof u.buf};
    struct cmsghdr *c = CMSG_FIRSTHDR(&m);
    c->cmsg_level = SOL_SOCKET;
    c->cmsg_type = SCM_RIGHTS;
    c->cmsg_len = CMSG_LEN(sizeof(int));
    memcpy(CMSG_DATA(c), &fd, sizeof fd);
    return sendmsg(sock, &m, 0) == 1 ? 0 : 1;
}

static int wait_for(int sig, siginfo_t *info, long ms) {
    sigset_t set;
    sigemptyset(&set);
    sigaddset(&set, sig);
    struct timespec ts = {ms / 1000, (ms % 1000) * 1000000};
    return sigtimedwait(&set, info, &ts);
}

static void gaps_test(const char *home) {
    char path[512], dir[512], sock[512];
    snprintf(path, sizeof path, "%s/cposix-gaps.txt", home);
    snprintf(dir, sizeof dir, "%s/cposix-gaps-dir", home);
    snprintf(sock, sizeof sock, "%s/cposix.sock", home);
    unlink(path);
    rmdir(dir);
    unlink(sock);
    struct stat st;
    umask(022);
    int fd = open(path, O_CREAT | O_RDWR | O_TRUNC, 0666);
    check(fd >= 0 && fstat(fd, &st) == 0 && (st.st_mode & 0777) == 0644, "umask applies to new files");
    umask(077);
    check(mkdir(dir, 0777) == 0 && stat(dir, &st) == 0 && (st.st_mode & 0777) == 0700, "umask applies to new folders");
    umask(022);
    rmdir(dir);
    char z = 1;
    errno = 0;
    check(STEP("ftruncate", ftruncate(fd, 100000) == 0) && STEP("fstat", fstat(fd, &st) == 0)
          && STEP("the new size", st.st_size == 100000)
          && STEP("pread at the end", pread(fd, &z, 1, 99999) == 1 && z == 0), "truncate grows a file");
    check(posix_fadvise(fd, 0, 0, POSIX_FADV_SEQUENTIAL) == 0, "fadvise");
    pwrite(fd, "mapped data", 11, 0);
    char *map = mmap(NULL, 8192, PROT_READ, MAP_PRIVATE, fd, 0);
    check(map != MAP_FAILED && memcmp(map, "mapped data", 11) == 0 && map[4096] == 0, "file mmap");
    if (map != MAP_FAILED) munmap(map, 8192);
    check(syscall(SYS_faccessat2, AT_FDCWD, path, R_OK | W_OK, AT_EACCESS) == 0, "faccessat2");
    struct flock fl = {.l_type = F_WRLCK, .l_whence = SEEK_SET, .l_start = 0, .l_len = 10};
    check(fcntl(fd, F_SETLK, &fl) == 0 && child_status(blocked_by_parent, path) == 0, "fcntl record locks");
    fl.l_type = F_UNLCK;
    check(fcntl(fd, F_SETLK, &fl) == 0 && child_status(lock_free, path) == 0, "fcntl unlock");
    fl.l_type = F_WRLCK;
    fcntl(fd, F_SETLK, &fl);
    int other = open(path, O_RDONLY);
    close(other);
    check(child_status(lock_free, path) == 0, "close drops record locks");
    errno = 0;
    check(STEP("flock LOCK_EX", flock(fd, LOCK_EX) == 0)
          && STEP("a second LOCK_EX would block", child_status(flock_busy, path) == 0)
          && STEP("flock LOCK_UN", flock(fd, LOCK_UN) == 0)
          && STEP("a LOCK_EX now succeeds", child_status(flock_free, path) == 0), "flock");
    int out = open("/tmp/cposix-copy", O_CREAT | O_RDWR | O_TRUNC, 0600);
    char cp[16] = {0};
    errno = 0;
    check(STEP("open the copy", out >= 0)
          && STEP("copy_file_range", copy_file_range(fd, &(off_t){0}, out, NULL, 11, 0) == 11)
          && STEP("pread the copy", pread(out, cp, 11, 0) == 11)
          && STEP("the bytes match", strcmp(cp, "mapped data") == 0), "copy_file_range");
    close(out);
    unlink("/tmp/cposix-copy");
    close(fd);
    unlink(path);
    char fifo[512];
    snprintf(fifo, sizeof fifo, "%s/cposix-fifo", home);
    unlink(fifo);
    check(mkfifo(fifo, 0600) == 0 && stat(fifo, &st) == 0 && S_ISFIFO(st.st_mode), "mkfifo");
    pid_t pid = fork();
    if (pid == 0) _exit(fifo_writer(fifo));
    int rf = open(fifo, O_RDONLY);
    char fb[8] = {0};
    ssize_t got = rf >= 0 ? read(rf, fb, 4) : -1;
    int fst = status_of(pid);
    check(got == 4 && strcmp(fb, "fifo") == 0 && WIFEXITED(fst) && WEXITSTATUS(fst) == 0 && read(rf, fb, 4) == 0, "read through a fifo");
    close(rf);
    unlink(fifo);
    int ls = socket(AF_UNIX, SOCK_STREAM, 0);
    struct sockaddr_un a = {.sun_family = AF_UNIX};
    strncpy(a.sun_path, sock, sizeof a.sun_path - 1);
    int bound = ls >= 0 && bind(ls, (struct sockaddr *)&a, sizeof a) == 0 && listen(ls, 4) == 0;
    check(bound && stat(sock, &st) == 0 && S_ISSOCK(st.st_mode), "unix socket bind");
    pid = fork();
    if (pid == 0) _exit(unix_client(sock));
    int c = accept(ls, NULL, NULL);
    char ub[8] = {0};
    struct ucred cred = {0};
    socklen_t cl = sizeof cred;
    int talked = c >= 0 && read(c, ub, 5) == 5 && strcmp(ub, "hello") == 0 && write(c, "world", 5) == 5;
    int peer = c >= 0 && getsockopt(c, SOL_SOCKET, SO_PEERCRED, &cred, &cl) == 0 && cred.uid == getuid();
    int ust = status_of(pid);
    check(talked && WIFEXITED(ust) && WEXITSTATUS(ust) == 0, "unix socket connect and accept");
    check(peer, "unix socket peer credentials");
    close(c);
    close(ls);
    errno = 0;
    int dead = socket(AF_UNIX, SOCK_STREAM, 0);
    check(connect(dead, (struct sockaddr *)&a, sizeof a) == -1 && errno == ECONNREFUSED, "connect with nobody listening");
    close(dead);
    unlink(sock);
    int rfd = open("/tmp/cposix-rights", O_CREAT | O_WRONLY | O_TRUNC, 0600);
    write(rfd, "passed", 6);
    close(rfd);
    int sv[2];
    socketpair(AF_UNIX, SOCK_STREAM, 0, sv);
    char num[16];
    snprintf(num, sizeof num, "%d", sv[1]);
    pid = fork();
    if (pid == 0) _exit(send_fd(num));
    char data = 0, rb[8] = {0};
    union {
        struct cmsghdr h;
        char buf[CMSG_SPACE(sizeof(int))];
    } u;
    struct iovec iov = {.iov_base = &data, .iov_len = 1};
    struct msghdr m = {.msg_iov = &iov, .msg_iovlen = 1, .msg_control = u.buf, .msg_controllen = sizeof u.buf};
    int passed = -1;
    if (recvmsg(sv[0], &m, 0) == 1 && data == 'r') {
        struct cmsghdr *h = CMSG_FIRSTHDR(&m);
        if (h && h->cmsg_type == SCM_RIGHTS) memcpy(&passed, CMSG_DATA(h), sizeof passed);
    }
    status_of(pid);
    check(passed >= 0 && read(passed, rb, 6) == 6 && strcmp(rb, "passed") == 0, "SCM_RIGHTS passes a descriptor");
    close(passed);
    close(sv[0]);
    close(sv[1]);
    unlink("/tmp/cposix-rights");
    sigset_t block;
    sigemptyset(&block);
    sigaddset(&block, SIGCHLD);
    sigaddset(&block, SIGUSR2);
    sigaddset(&block, SIGALRM);
    sigprocmask(SIG_BLOCK, &block, NULL);
    pid = fork();
    if (pid == 0) _exit(7);
    siginfo_t info;
    memset(&info, 0, sizeof info);
    int sig = wait_for(SIGCHLD, &info, 3000);
    check(sig == SIGCHLD && info.si_pid == pid && info.si_code == CLD_EXITED && info.si_status == 7, "SIGCHLD carries the exit status");
    status_of(pid);
    pid = fork();
    if (pid == 0) {
        for (;;) pause();
    }
    kill(pid, SIGTERM);
    memset(&info, 0, sizeof info);
    sig = wait_for(SIGCHLD, &info, 3000);
    check(sig == SIGCHLD && info.si_pid == pid && info.si_code == CLD_KILLED && info.si_status == SIGTERM, "SIGCHLD reports the killing signal");
    status_of(pid);
    errno = 0;
    check(wait_for(SIGUSR2, NULL, 50) == -1 && errno == EAGAIN, "sigtimedwait times out");
    raise(SIGUSR2);
    sigset_t pend;
    sigemptyset(&pend);
    check(sigpending(&pend) == 0 && sigismember(&pend, SIGUSR2) && wait_for(SIGUSR2, NULL, 0) == SIGUSR2, "sigpending");
    struct itimerval it = {{0, 0}, {0, 50000}}, left;
    check(setitimer(ITIMER_REAL, &it, NULL) == 0 && getitimer(ITIMER_REAL, &left) == 0 && left.it_value.tv_usec + left.it_value.tv_sec > 0 && wait_for(SIGALRM, NULL, 3000) == SIGALRM, "setitimer");
    timer_t t;
    struct sigevent ev = {.sigev_notify = SIGEV_SIGNAL, .sigev_signo = SIGUSR2, .sigev_value.sival_int = 42};
    struct itimerspec ts = {{0, 0}, {0, 30000000}};
    memset(&info, 0, sizeof info);
    int made = timer_create(CLOCK_MONOTONIC, &ev, &t) == 0;
    check(made && timer_settime(t, 0, &ts, NULL) == 0 && wait_for(SIGUSR2, &info, 3000) == SIGUSR2 && info.si_code == SI_TIMER && info.si_value.sival_int == 42 && timer_delete(t) == 0, "timer_create");
    sigprocmask(SIG_UNBLOCK, &block, NULL);
    check(setpriority(PRIO_PROCESS, 0, 5) == 0 && getpriority(PRIO_PROCESS, 0) == 5, "setpriority");
    int procfd = open("/proc", O_RDONLY | O_DIRECTORY);
    char rel[32], statb[64] = {0};
    snprintf(rel, sizeof rel, "%d/stat", (int)getpid());
    int sf = procfd >= 0 ? openat(procfd, rel, O_RDONLY) : -1;
    int pl = snprintf(path, sizeof path, "%d (", (int)getpid());
    check(sf >= 0 && read(sf, statb, sizeof statb - 1) > pl && strncmp(statb, path, pl) == 0, "openat relative to /proc");
    close(sf);
    close(procfd);
}

static void event_test(void) {
    pthread_attr_t attr;
    void *stack = NULL;
    size_t size = 0;
    check(pthread_getattr_np(pthread_self(), &attr) == 0 && pthread_attr_getstack(&attr, &stack, &size) == 0 && stack && size >= 4096 && size <= (64 << 20), "main thread stack from pthread_getattr_np");
    long page = sysconf(_SC_PAGESIZE);
    char *m = mmap(NULL, 2 * page, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    memset(m, 'q', 2 * page);
    char *grown = mremap(m, 2 * page, 64 * page, MREMAP_MAYMOVE);
    int kept = grown != MAP_FAILED && grown[0] == 'q' && grown[2 * page - 1] == 'q' && grown[63 * page] == 0;
    char *shrunk = kept ? mremap(grown, 64 * page, page, 0) : MAP_FAILED;
    check(kept && shrunk == grown && shrunk[0] == 'q', "mremap grows, moves and shrinks");
    if (shrunk != MAP_FAILED) munmap(shrunk, page);
    char *gone = mmap(NULL, page, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    munmap(gone, page);
    errno = 0;
    check(mremap(gone, page, 2 * page, 0) == MAP_FAILED && errno == EFAULT, "mremap of an unmapped address gives EFAULT");
    struct timespec res = {0, 0};
    check(clock_getres(CLOCK_MONOTONIC, &res) == 0 && res.tv_sec == 0 && res.tv_nsec > 0 && res.tv_nsec <= 1000000, "clock_getres");
    char info[4096] = {0};
    int mf = open("/proc/meminfo", O_RDONLY);
    ssize_t got = mf >= 0 ? read(mf, info, sizeof info - 1) : -1;
    close(mf);
    unsigned long total = 0, swap = 1;
    char *t = got > 0 ? strstr(info, "MemTotal:") : NULL, *w = got > 0 ? strstr(info, "SwapTotal:") : NULL;
    check(t && w && sscanf(t, "MemTotal: %lu kB", &total) == 1 && sscanf(w, "SwapTotal: %lu kB", &swap) == 1 && total > 0 && swap == 0 && strstr(info, "MemAvailable:") && strstr(info, "SwapFree:"), "/proc/meminfo");
    int ev = eventfd(0, EFD_NONBLOCK);
    uint64_t v = 0;
    int empty = read(ev, &v, 8) == -1 && errno == EAGAIN;
    v = 3;
    write(ev, &v, 8);
    v = 4;
    write(ev, &v, 8);
    v = 0;
    check(ev >= 0 && empty && read(ev, &v, 8) == 8 && v == 7, "eventfd");
    int sem = eventfd(2, EFD_SEMAPHORE);
    uint64_t a = 0, b = 0;
    check(read(sem, &a, 8) == 8 && read(sem, &b, 8) == 8 && a == 1 && b == 1, "eventfd semaphore");
    close(sem);
    int tf = timerfd_create(CLOCK_MONOTONIC, 0);
    struct itimerspec its = {{0, 10000000}, {0, 20000000}};
    uint64_t ticks = 0;
    struct timespec t0, t1;
    clock_gettime(CLOCK_MONOTONIC, &t0);
    int armed = tf >= 0 && timerfd_settime(tf, 0, &its, NULL) == 0 && read(tf, &ticks, 8) == 8;
    clock_gettime(CLOCK_MONOTONIC, &t1);
    long ms = (t1.tv_sec - t0.tv_sec) * 1000 + (t1.tv_nsec - t0.tv_nsec) / 1000000;
    check(armed && ticks >= 1 && ms >= 15 && ms < 2000, "timerfd");
    int ep = epoll_create1(EPOLL_CLOEXEC);
    int p[2];
    pipe(p);
    struct epoll_event e = {.events = EPOLLIN, .data.u64 = 11};
    int added = ep >= 0 && epoll_ctl(ep, EPOLL_CTL_ADD, ev, &e) == 0;
    e.data.u64 = 22;
    added = added && epoll_ctl(ep, EPOLL_CTL_ADD, p[0], &e) == 0;
    e.data.u64 = 33;
    added = added && epoll_ctl(ep, EPOLL_CTL_ADD, tf, &e) == 0;
    errno = 0;
    int dup_add = epoll_ctl(ep, EPOLL_CTL_ADD, p[0], &e) == -1 && errno == EEXIST;
    struct itimerspec off = {{0, 0}, {0, 0}};
    timerfd_settime(tf, 0, &off, NULL);
    struct epoll_event out[4];
    int quiet = epoll_wait(ep, out, 4, 30) == 0;
    write(p[1], "x", 1);
    int one = epoll_wait(ep, out, 4, 1000) == 1 && out[0].data.u64 == 22 && (out[0].events & EPOLLIN);
    int still = epoll_wait(ep, out, 4, 0) == 1;
    char c;
    read(p[0], &c, 1);
    v = 1;
    write(ev, &v, 8);
    int counter = epoll_wait(ep, out, 4, 1000) == 1 && out[0].data.u64 == 11;
    read(ev, &v, 8);
    struct itimerspec soon = {{0, 0}, {0, 20000000}};
    timerfd_settime(tf, 0, &soon, NULL);
    int timed = epoll_wait(ep, out, 4, 2000) == 1 && out[0].data.u64 == 33;
    close(p[1]);
    int hup = epoll_wait(ep, out, 4, 1000) >= 1;
    e.events = EPOLLIN | EPOLLONESHOT;
    e.data.u64 = 44;
    epoll_ctl(ep, EPOLL_CTL_MOD, p[0], &e);
    epoll_ctl(ep, EPOLL_CTL_DEL, tf, NULL);
    int once = epoll_wait(ep, out, 4, 0) == 1 && out[0].data.u64 == 44 && epoll_wait(ep, out, 4, 0) == 0;
    check(added && dup_add && quiet && one && still && counter && timed && hup && once, "epoll");
    close(p[0]);
    close(ep);
    close(ev);
    close(tf);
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
    gaps_test(home);
    event_test();
    if (failures) {
        printf("cposix: %d failed\n", failures);
        return 1;
    }
    printf("cposix ok\n");
    return 0;
}
