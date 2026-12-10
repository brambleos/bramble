#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/statvfs.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#ifndef F_OFD_GETLK
#define F_OFD_GETLK 36
#define F_OFD_SETLK 37
#define F_OFD_SETLKW 38
#endif

static int failures;

static void check(int ok, const char *what) {
    if (ok) {
        printf("ok %s\n", what);
    } else {
        printf("BAD %s (errno %d %s)\n", what, errno, strerror(errno));
        failures++;
    }
    fflush(stdout);
}

static unsigned char byte_at(size_t i, unsigned seed) {
    return (unsigned char)((i * 131 + (i >> 12) * 7 + seed) & 0xff);
}

static void fill(unsigned char *p, size_t n, size_t from, unsigned seed) {
    for (size_t i = 0; i < n; i++) p[i] = byte_at(from + i, seed);
}

static int write_all(int fd, size_t size, unsigned seed) {
    static unsigned char buf[65536];
    for (size_t at = 0; at < size;) {
        size_t n = size - at < sizeof buf ? size - at : sizeof buf;
        fill(buf, n, at, seed);
        ssize_t w = pwrite(fd, buf, n, at);
        if (w <= 0) return -1;
        at += w;
    }
    return 0;
}

static long first_bad(int fd, size_t size, unsigned seed) {
    static unsigned char buf[65536];
    for (size_t at = 0; at < size;) {
        size_t n = size - at < sizeof buf ? size - at : sizeof buf;
        ssize_t r = pread(fd, buf, n, at);
        if (r <= 0) return (long)at;
        for (ssize_t i = 0; i < r; i++)
            if (buf[i] != byte_at(at + i, seed)) return (long)(at + i);
        at += r;
    }
    return -1;
}

static void parent_of(const char *path, char *out, size_t n) {
    snprintf(out, n, "%s", path);
    char *slash = strrchr(out, '/');
    if (slash == out) slash[1] = 0;
    else if (slash) *slash = 0;
    else snprintf(out, n, ".");
}

static int durable(int argc, char **argv) {
    if (argc < 4) return 2;
    size_t size = strtoul(argv[1], 0, 0);
    unsigned seed = strtoul(argv[2], 0, 0);
    for (int k = 3; k < argc; k++) {
        if (argv[k][0] == '+') {
            char dir[512];
            parent_of(argv[k] + 1, dir, sizeof dir);
            int fd = open(argv[k] + 1, O_CREAT | O_RDWR | O_TRUNC, 0644);
            int dfd = open(dir, O_RDONLY | O_DIRECTORY);
            if (fd < 0 || dfd < 0 || write_all(fd, size, seed) != 0 || fsync(fd) != 0 || unlink(argv[k] + 1) != 0 || fsync(dfd) != 0) {
                perror(argv[k] + 1);
                return 1;
            }
            close(dfd);
            printf("held %s\n", argv[k] + 1);
            continue;
        }
        int data_only = k % 2 == 0;
        int fd = open(argv[k], O_CREAT | O_RDWR | O_TRUNC, 0644);
        if (fd < 0 || write_all(fd, size, seed + k) != 0) {
            perror(argv[k]);
            return 1;
        }
        if ((data_only ? fdatasync(fd) : fsync(fd)) != 0) {
            perror("fsync");
            return 1;
        }
        char dir[512];
        parent_of(argv[k], dir, sizeof dir);
        int dfd = open(dir, O_RDONLY | O_DIRECTORY);
        if (dfd < 0 || fsync(dfd) != 0) {
            perror(dir);
            return 1;
        }
        close(dfd);
        printf("%s %s\n", data_only ? "fdatasynced" : "fsynced", argv[k]);
    }
    printf("durable done\n");
    fflush(stdout);
    for (;;) pause();
}

static int churn(int argc, char **argv) {
    for (int k = 1; k < argc; k++) {
        char a[512], b[512], line[32];
        snprintf(a, sizeof a, "%s/sd", argv[k]);
        if (mkdir(a, 0755) != 0) return perror(a), 1;
        snprintf(a, sizeof a, "%s/s", argv[k]);
        int fd = open(a, O_CREAT | O_WRONLY | O_TRUNC, 0644);
        int n = snprintf(line, sizeof line, "line%d\n", k - 1);
        if (fd < 0 || write(fd, line, n) != n || close(fd) != 0) return perror(a), 1;
        snprintf(b, sizeof b, "%s/sd/s", argv[k]);
        if (rename(a, b) != 0) return perror(b), 1;
        snprintf(a, sizeof a, "%s/sd/big", argv[k]);
        fd = open(a, O_CREAT | O_WRONLY | O_TRUNC, 0644);
        if (fd < 0 || write_all(fd, 300000, k - 1) != 0 || close(fd) != 0) return perror(a), 1;
        snprintf(a, sizeof a, "%s/gone", argv[k]);
        if (unlink(a) != 0) return perror(a), 1;
    }
    return 0;
}

static int same(int argc, char **argv) {
    if (argc < 4) return 2;
    size_t size = strtoul(argv[2], 0, 0);
    int fd = open(argv[1], O_RDONLY);
    struct stat st;
    if (fd < 0 || fstat(fd, &st) != 0) {
        printf("missing %s\n", argv[1]);
        return 1;
    }
    long bad = first_bad(fd, size, strtoul(argv[3], 0, 0));
    if ((size_t)st.st_size != size || bad >= 0) {
        printf("differs %s: %lld bytes, first bad byte %ld\n", argv[1], (long long)st.st_size, bad);
        return 1;
    }
    printf("same %s\n", argv[1]);
    return 0;
}

static int map(int argc, char **argv) {
    if (argc < 5) return 2;
    size_t size = strtoul(argv[1], 0, 0);
    unsigned seed = strtoul(argv[2], 0, 0);
    unsigned char *maps[16];
    int n = 0;
    for (int k = 4; k < argc && n < 16; k++, n++) {
        int fd = open(argv[k], O_CREAT | O_RDWR | O_TRUNC, 0644);
        if (fd < 0 || ftruncate(fd, size) != 0) {
            perror(argv[k]);
            return 1;
        }
        maps[n] = mmap(0, size, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
        if (maps[n] == MAP_FAILED) {
            perror("mmap");
            return 1;
        }
        close(fd);
        fill(maps[n], size, 0, seed + k);
        printf("mapped %s\n", argv[k]);
    }
    printf("map done\n");
    fflush(stdout);
    sleep(atoi(argv[3]));
    for (int k = 0; k < n; k++) {
        fill(maps[k], size, 0, seed + 100);
        munmap(maps[k], size);
    }
    return 0;
}

static unsigned long long avail(const char *dir) {
    struct statvfs s;
    return statvfs(dir, &s) == 0 ? (unsigned long long)s.f_bavail * s.f_frsize : 0;
}

static int unlinked(int argc, char **argv) {
    if (argc < 2) return 2;
    const char *dir = argv[1];
    size_t size = 1 << 20;
    char path[512], other[512];
    snprintf(path, sizeof path, "%s/cstore-unlinked", dir);
    unsigned long long before = avail(dir);
    int fd = open(path, O_CREAT | O_RDWR | O_TRUNC, 0644);
    check(fd >= 0 && write_all(fd, size, 3) == 0, "write a 1 MiB file");
    int ro = open(path, O_RDONLY);
    check(ro >= 0, "open it a second time");
    check(unlink(path) == 0, "unlink it while open");
    struct stat st;
    check(access(path, F_OK) != 0 && errno == ENOENT, "the name is gone");
    check(fstat(fd, &st) == 0 && st.st_nlink == 0 && st.st_size == (off_t)size, "fstat shows no links and the full size");
    for (int k = 0; k < 6; k++) {
        snprintf(other, sizeof other, "%s/cstore-churn%d", dir, k);
        int o = open(other, O_CREAT | O_WRONLY | O_TRUNC, 0644);
        write_all(o, 200000, 50 + k);
        close(o);
        if (k % 2) unlink(other);
    }
    check(first_bad(fd, size, 3) < 0, "the data is intact after other files came and went");
    check(first_bad(ro, size, 3) < 0, "the second descriptor reads the same data");
    unsigned char tail[4096];
    fill(tail, sizeof tail, size, 3);
    check(pwrite(fd, tail, sizeof tail, size) == (ssize_t)sizeof tail, "write past the end of the unlinked file");
    check(first_bad(ro, size + sizeof tail, 3) < 0, "the other descriptor sees the new end");
    unsigned char *m = mmap(0, size, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    check(m != MAP_FAILED && m[size - 1] == byte_at(size - 1, 3), "map the unlinked file");
    if (m != MAP_FAILED) {
        m[0] = byte_at(0, 3);
        munmap(m, size);
    }
    check(ftruncate(fd, size / 2) == 0 && fstat(ro, &st) == 0 && st.st_size == (off_t)(size / 2), "truncate the unlinked file");
    close(fd);
    check(first_bad(ro, size / 2, 3) < 0, "the data stays while one descriptor is open");
    pid_t child = fork();
    if (child == 0) _exit(first_bad(ro, size / 2, 3) < 0 ? 0 : 1);
    int status = -1;
    waitpid(child, &status, 0);
    check(WIFEXITED(status) && WEXITSTATUS(status) == 0, "a forked child reads it through the inherited descriptor");
    check(open(path, O_RDONLY) < 0 && errno == ENOENT, "the old name still cannot be opened");
    close(ro);
    for (int k = 0; k < 6; k += 2) {
        snprintf(other, sizeof other, "%s/cstore-churn%d", dir, k);
        unlink(other);
    }
    unsigned long long after = 0;
    for (int tries = 0; tries < 40; tries++) {
        after = avail(dir);
        if (after + (64 << 10) >= before) break;
        usleep(100000);
    }
    if (after + (64 << 10) < before) printf("free space %llu before, %llu after\n", before, after);
    check(after + (64 << 10) >= before, "the space comes back after the last close");
    printf("cstore unlinked %s: %s\n", dir, failures ? "FAILED" : "all ok");
    return failures != 0;
}

static int lock_at(int fd, int cmd, short type, off_t start, off_t len) {
    struct flock l = {.l_type = type, .l_whence = SEEK_SET, .l_start = start, .l_len = len};
    return fcntl(fd, cmd, &l);
}

static struct flock probe(int fd, int cmd, short type, off_t start, off_t len) {
    struct flock l = {.l_type = type, .l_whence = SEEK_SET, .l_start = start, .l_len = len};
    if (fcntl(fd, cmd, &l) != 0) l.l_type = -1;
    return l;
}

static int locks(int argc, char **argv) {
    if (argc < 2) return 2;
    char path[512];
    snprintf(path, sizeof path, "%s/cstore-locks", argv[1]);
    int a = open(path, O_CREAT | O_RDWR | O_TRUNC, 0644);
    int b = open(path, O_RDWR);
    check(a >= 0 && b >= 0 && write_all(a, 4096, 1) == 0, "open the lock file twice");
    check(lock_at(a, F_SETLK, F_WRLCK, 0, 10) == 0, "F_SETLK a write lock");
    check(lock_at(b, F_SETLK, F_WRLCK, 5, 10) == 0, "the same process may take an overlapping POSIX lock");
    int p[2];
    pipe(p);
    pid_t child = fork();
    if (child == 0) {
        int c = open(path, O_RDWR);
        struct flock g = probe(c, F_GETLK, F_RDLCK, 0, 1);
        int ok = g.l_type == F_WRLCK && g.l_pid == getppid();
        ok = ok && lock_at(c, F_SETLK, F_RDLCK, 3, 1) == -1 && (errno == EAGAIN || errno == EACCES);
        ok = ok && lock_at(c, F_SETLK, F_WRLCK, 100, 1) == 0;
        g = probe(c, F_OFD_GETLK, F_WRLCK, 0, 1);
        ok = ok && g.l_type == F_WRLCK && g.l_pid == getppid();
        char x = ok ? 'y' : 'n';
        write(p[1], &x, 1);
        read(p[0], &x, 1);
        _exit(0);
    }
    char got = 0;
    read(p[0], &got, 1);
    check(got == 'y', "another process sees the lock with F_GETLK and F_OFD_GETLK and cannot take it");
    struct flock g = probe(a, F_GETLK, F_WRLCK, 100, 1);
    check(g.l_type == F_WRLCK && g.l_pid == child, "F_GETLK names the other process");
    write(p[1], "x", 1);
    int status;
    waitpid(child, &status, 0);
    g = probe(a, F_GETLK, F_WRLCK, 100, 1);
    check(g.l_type == F_UNLCK, "a process's locks go when it exits");
    check(lock_at(a, F_SETLK, F_UNLCK, 0, 0) == 0, "unlock everything");
    check(lock_at(a, F_OFD_SETLK, F_WRLCK, 20, 10) == 0, "F_OFD_SETLK a write lock");
    errno = 0;
    check(lock_at(b, F_OFD_SETLK, F_WRLCK, 25, 1) == -1 && errno == EAGAIN, "another open file in the same process conflicts with it");
    g = probe(b, F_OFD_GETLK, F_RDLCK, 21, 1);
    check(g.l_type == F_WRLCK && g.l_pid == -1 && g.l_start == 20 && g.l_len == 10, "F_OFD_GETLK reports it with l_pid -1");
    g = probe(b, F_GETLK, F_RDLCK, 21, 1);
    check(g.l_type == F_WRLCK && g.l_pid == -1, "F_GETLK sees it too");
    struct flock bad = {.l_type = F_RDLCK, .l_whence = SEEK_SET, .l_start = 0, .l_len = 1, .l_pid = 1};
    errno = 0;
    check(fcntl(b, F_OFD_SETLK, &bad) == -1 && errno == EINVAL, "F_OFD_SETLK refuses a nonzero l_pid");
    int dup_a = dup(a);
    close(dup_a);
    errno = 0;
    check(lock_at(b, F_OFD_SETLK, F_RDLCK, 22, 1) == -1 && errno == EAGAIN, "closing a duplicate keeps the OFD lock");
    child = fork();
    if (child == 0) _exit(lock_at(a, F_OFD_SETLK, F_RDLCK, 20, 10) == 0 ? 0 : 1);
    waitpid(child, &status, 0);
    check(WIFEXITED(status) && WEXITSTATUS(status) == 0, "a child shares the lock through the inherited open file");
    close(a);
    check(lock_at(b, F_OFD_SETLK, F_WRLCK, 20, 10) == 0, "the lock goes with the last descriptor of its open file");
    check(lock_at(b, F_OFD_SETLKW, F_UNLCK, 0, 0) == 0, "F_OFD_SETLKW unlocks");
    close(b);
    unlink(path);
    printf("cstore locks %s: %s\n", argv[1], failures ? "FAILED" : "all ok");
    return failures != 0;
}

static int run_sql(const char *sqlite, const char *db, const char *sql, char *out, size_t n) {
    int p[2];
    if (pipe(p) != 0) return -1;
    pid_t pid = fork();
    if (pid == 0) {
        dup2(p[1], 1);
        dup2(p[1], 2);
        close(p[0]);
        close(p[1]);
        execl(sqlite, "sqlite3", db, sql, (char *)0);
        _exit(127);
    }
    close(p[1]);
    size_t got = 0;
    ssize_t r;
    while (got + 1 < n && (r = read(p[0], out + got, n - 1 - got)) > 0) got += r;
    out[got] = 0;
    close(p[0]);
    int status = 0;
    waitpid(pid, &status, 0);
    return WIFEXITED(status) ? WEXITSTATUS(status) : -1;
}

static int marker(const char *path, const char *want) {
    for (int tries = 0; tries < 600; tries++) {
        char buf[64] = {0};
        int fd = open(path, O_RDONLY);
        if (fd >= 0) {
            read(fd, buf, sizeof buf - 1);
            close(fd);
            if (strstr(buf, want)) return 1;
        }
        usleep(50000);
    }
    return 0;
}

static int wal(int argc, char **argv) {
    if (argc < 3) return 2;
    const char *sqlite = argv[1], *db = argv[2];
    char mark[512], side[512], out[4096];
    snprintf(mark, sizeof mark, "%s.mark", db);
    unlink(db);
    unlink(mark);
    int in[2], back[2];
    pipe(in);
    pipe(back);
    char cmd[600];
    snprintf(cmd, sizeof cmd, ".output %s", mark);
    pid_t a = fork();
    if (a == 0) {
        dup2(in[0], 0);
        dup2(back[1], 1);
        dup2(back[1], 2);
        close(in[0]);
        close(in[1]);
        close(back[0]);
        close(back[1]);
        execl(sqlite, "sqlite3", "-cmd", "pragma journal_mode=wal", "-cmd", "create table t(a)", "-cmd", "insert into t values(1)", "-cmd", "begin",
              "-cmd", "insert into t values(2)", "-cmd", cmd, "-cmd", ".print first", "-cmd", ".output stdout", db, (char *)0);
        _exit(127);
    }
    close(in[0]);
    close(back[1]);
    check(marker(mark, "first"), "the first process is inside a write transaction");
    snprintf(side, sizeof side, "%s-wal", db);
    check(access(side, F_OK) == 0, "the -wal file exists");
    snprintf(side, sizeof side, "%s-shm", db);
    check(access(side, F_OK) == 0, "the -shm file exists");
    int r = run_sql(sqlite, db, "select 10+count(*) from t", out, sizeof out);
    check(r == 0 && strstr(out, "11"), "a second process reads the last commit while the first writes");
    if (!strstr(out, "11")) printf("got %d: %s\n", r, out);
    r = run_sql(sqlite, db, "insert into t values(9)", out, sizeof out);
    check(r != 0 && strstr(out, "locked"), "a second process cannot write at the same time");
    if (!strstr(out, "locked")) printf("got %d: %s\n", r, out);
    dprintf(in[1], "commit;\n%s\n.print second\n.output stdout\n", cmd);
    check(marker(mark, "second"), "the first process commits");
    r = run_sql(sqlite, db, "insert into t values(3); select 20+count(*) from t", out, sizeof out);
    check(r == 0 && strstr(out, "23"), "a second process sees the commit and writes after it");
    if (!strstr(out, "23")) printf("got %d: %s\n", r, out);
    dprintf(in[1], "select 'rows ' || group_concat(a) from t;\n");
    close(in[1]);
    size_t got = 0;
    ssize_t n;
    while (got + 1 < sizeof out && (n = read(back[0], out + got, sizeof out - 1 - got)) > 0) got += n;
    out[got] = 0;
    close(back[0]);
    int status = -1;
    waitpid(a, &status, 0);
    check(WIFEXITED(status) && WEXITSTATUS(status) == 0 && strstr(out, "wal") && strstr(out, "rows 1,2,3"), "the first process sees the second one's row");
    if (!strstr(out, "rows 1,2,3")) printf("got %#x: %s\n", status, out);
    snprintf(side, sizeof side, "%s-wal", db);
    check(access(side, F_OK) != 0, "the -wal file goes with the last connection");
    snprintf(side, sizeof side, "%s-shm", db);
    check(access(side, F_OK) != 0, "the -shm file goes with the last connection");
    r = run_sql(sqlite, db, "pragma journal_mode; pragma integrity_check; select count(*) from t", out, sizeof out);
    check(r == 0 && strstr(out, "wal\nok\n3"), "the database stays in WAL mode and checks clean");
    if (!strstr(out, "wal\nok\n3")) printf("got %d: %s\n", r, out);
    unlink(db);
    unlink(mark);
    printf("cstore wal %s: %s\n", db, failures ? "FAILED" : "all ok");
    return failures != 0;
}

int main(int argc, char **argv) {
    setvbuf(stdout, 0, _IOLBF, 0);
    if (argc < 2) {
        fprintf(stderr, "usage: cstore durable|churn|same|map|unlinked|locks|wal ...\n");
        return 2;
    }
    const char *cmd = argv[1];
    argc--;
    argv++;
    if (strcmp(cmd, "durable") == 0) return durable(argc, argv);
    if (strcmp(cmd, "churn") == 0) return churn(argc, argv);
    if (strcmp(cmd, "same") == 0) return same(argc, argv);
    if (strcmp(cmd, "map") == 0) return map(argc, argv);
    if (strcmp(cmd, "unlinked") == 0) return unlinked(argc, argv);
    if (strcmp(cmd, "locks") == 0) return locks(argc, argv);
    if (strcmp(cmd, "wal") == 0) return wal(argc, argv);
    return 2;
}
