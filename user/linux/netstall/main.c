#include <errno.h>
#include <dirent.h>
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static volatile sig_atomic_t stop;

static double now_ms(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec * 1e3 + t.tv_nsec / 1e6;
}

static void on_stop(int sig) {
    (void)sig;
    stop = 1;
}

static void ticker(void) {
    signal(SIGUSR1, on_stop);
    int up[2], down[2];
    if (pipe(up) || pipe(down)) {
        _exit(1);
    }
    pid_t echo = fork();
    if (echo == 0) {
        char c;
        while (read(up[0], &c, 1) == 1 && write(down[1], &c, 1) == 1) {
        }
        _exit(0);
    }
    struct timespec nap = {0, 20 * 1000 * 1000};
    double last = now_ms(), gap = 0, trip = 0;
    long ticks = 0;
    while (!stop) {
        nanosleep(&nap, 0);
        double t = now_ms();
        if (t - last > gap) {
            gap = t - last;
        }
        last = t;
        ticks++;
        char c = 'x';
        double a = now_ms();
        if (write(up[1], &c, 1) != 1 || read(down[0], &c, 1) != 1) {
            break;
        }
        if (now_ms() - a > trip) {
            trip = now_ms() - a;
        }
    }
    kill(echo, SIGKILL);
    waitpid(echo, 0, 0);
    printf("ticker: %ld ticks, longest gap %.0f ms, longest pipe round trip %.0f ms\n", ticks, gap, trip);
    fflush(stdout);
    _exit(0);
}

static int speed(const char *path) {
    static char buf[1 << 20];
    double a = now_ms();
    int fd = open(path, O_RDONLY);
    if (fd < 0) {
        printf("speed: open %s: %s\n", path, strerror(errno));
        return 1;
    }
    long long total = 0;
    ssize_t n;
    while ((n = read(fd, buf, sizeof buf)) > 0) {
        total += n;
    }
    int e = errno;
    close(fd);
    double s = (now_ms() - a) / 1000;
    if (n < 0) {
        printf("speed: read failed after %lld bytes: %s\n", total, strerror(e));
        return 1;
    }
    printf("speed: %lld bytes in %.2f s, %.2f MB/s\n", total, s, total / s / 1e6);
    return 0;
}

static int fails;

static void check(int ok, const char *what) {
    printf("ops: %s %s\n", what, ok ? "ok" : "FAILED");
    if (!ok) {
        fails++;
    }
}

static int ops(const char *dir) {
    char a[512], b[512], d[512];
    snprintf(a, sizeof a, "%s/ops-a.bin", dir);
    snprintf(b, sizeof b, "%s/ops-b.bin", dir);
    snprintf(d, sizeof d, "%s/ops-dir", dir);
    static char data[300000], back[300000];
    for (size_t i = 0; i < sizeof data; i++) {
        data[i] = (char)(i * 7 + 3);
    }
    unlink(a);
    unlink(b);
    rmdir(d);
    int fd = open(a, O_CREAT | O_EXCL | O_WRONLY, 0644);
    check(fd >= 0, "create with O_CREAT|O_EXCL");
    check(fd >= 0 && write(fd, data, sizeof data) == (ssize_t)sizeof data, "write 300000 bytes");
    if (fd >= 0) {
        close(fd);
    }
    int again = open(a, O_CREAT | O_EXCL | O_WRONLY, 0644);
    check(again < 0 && errno == EEXIST, "second O_CREAT|O_EXCL refused");
    check(rename(a, b) == 0, "rename");
    check(access(a, F_OK) != 0 && access(b, F_OK) == 0, "only the new name exists");
    fd = open(b, O_RDONLY);
    ssize_t got = 0, n;
    while (fd >= 0 && got < (ssize_t)sizeof back && (n = read(fd, back + got, sizeof back - got)) > 0) {
        got += n;
    }
    if (fd >= 0) {
        close(fd);
    }
    check(got == (ssize_t)sizeof data && !memcmp(data, back, sizeof data), "read back matches");
    check(mkdir(d, 0755) == 0, "mkdir");
    check(mkdir(d, 0755) != 0 && errno == EEXIST, "second mkdir refused");
    check(rmdir(d) == 0, "rmdir");
    check(unlink(b) == 0, "unlink");
    check(unlink(b) != 0 && errno == ENOENT, "second unlink refused");
    printf("ops: %s\n", fails ? "some steps failed" : "all steps passed");
    return fails != 0;
}

static double listing(const char *dir, int from, int count, double *worst) {
    double total = 0;
    for (int i = from; i < from + count; i++) {
        char p[512];
        snprintf(p, sizeof p, "%s/d%d", dir, i);
        double a = now_ms();
        DIR *d = opendir(p);
        if (d) {
            while (readdir(d)) {
            }
            closedir(d);
        }
        double t = now_ms() - a;
        total += t;
        if (t > *worst) {
            *worst = t;
        }
    }
    return total / count;
}

static int list(const char *dir, int count, const char *file) {
    setvbuf(stdout, 0, _IONBF, 0);
    double alone_worst = 0, busy_worst = 0;
    double alone = listing(dir, 0, count, &alone_worst);
    pid_t r = fork();
    if (r == 0) {
        size_t size = 20 << 20;
        char *buf = malloc(size);
        int fd = open(file, O_RDONLY);
        while (buf && fd >= 0) {
            lseek(fd, 0, SEEK_SET);
            while (read(fd, buf, size) > 0) {
            }
        }
        _exit(1);
    }
    usleep(500000);
    double busy = listing(dir, count, count, &busy_worst);
    kill(r, SIGKILL);
    waitpid(r, 0, 0);
    printf("list: %d folders alone average %.1f ms longest %.1f ms; %d folders during a 20 MB read loop average %.1f ms longest %.1f ms\n", count, alone, alone_worst, count, busy, busy_worst);
    return 0;
}

static int run(const char *cmd) {
    setvbuf(stdout, 0, _IONBF, 0);
    pid_t t = fork();
    if (t == 0) {
        ticker();
    }
    usleep(300000);
    printf("stalled command: starting\n");
    double a = now_ms();
    int st = system(cmd);
    printf("stalled command: exit %d after %.1f s\n", WIFEXITED(st) ? WEXITSTATUS(st) : -1, (now_ms() - a) / 1000);
    usleep(300000);
    kill(t, SIGUSR1);
    waitpid(t, 0, 0);
    return 0;
}

int main(int argc, char **argv) {
    if (argc < 3) {
        fprintf(stderr, "usage: netstall read|speed|ops|run|list ARG [COUNT FILE]\n");
        return 2;
    }
    if (!strcmp(argv[1], "speed")) {
        return speed(argv[2]);
    }
    if (!strcmp(argv[1], "ops")) {
        return ops(argv[2]);
    }
    if (!strcmp(argv[1], "run")) {
        return run(argv[2]);
    }
    if (!strcmp(argv[1], "list") && argc >= 5) {
        return list(argv[2], atoi(argv[3]), argv[4]);
    }
    setvbuf(stdout, 0, _IONBF, 0);
    pid_t t = fork();
    if (t == 0) {
        ticker();
    }
    usleep(300000);
    printf("stalled read: starting\n");
    double a = now_ms();
    int fd = open(argv[2], O_RDONLY);
    int open_err = errno;
    long n = -1;
    int read_err = 0;
    if (fd >= 0) {
        static char buf[1 << 16];
        n = read(fd, buf, sizeof buf);
        read_err = errno;
        close(fd);
    }
    double took = (now_ms() - a) / 1000;
    if (fd < 0) {
        printf("stalled read: open failed (%s) after %.1f s\n", strerror(open_err), took);
    } else if (n < 0) {
        printf("stalled read: read failed (%s) after %.1f s\n", strerror(read_err), took);
    } else {
        printf("stalled read: read %ld bytes after %.1f s\n", n, took);
    }
    usleep(300000);
    kill(t, SIGUSR1);
    waitpid(t, 0, 0);
    return 0;
}
