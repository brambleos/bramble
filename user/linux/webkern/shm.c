#include "common.h"

#ifndef F_SEAL_FUTURE_WRITE
#define F_SEAL_FUTURE_WRITE 0x0010
#endif

#define ROUNDS 2000
#define SPINS 200
#define SIZE (1 << 20)

struct shared {
    sem_t to_child;
    sem_t to_parent;
    atomic_long turn;
    atomic_long counter;
    char parent_note[64];
    char child_note[64];
};

static void memfd_basics(void) {
    int fd = memfd_create("webkern", MFD_CLOEXEC | MFD_ALLOW_SEALING);
    check(fd >= 0, "memfd_create with MFD_CLOEXEC|MFD_ALLOW_SEALING");
    if (fd < 0) return;
    check(cloexec(fd), "MFD_CLOEXEC sets FD_CLOEXEC");
    struct stat st;
    check(fstat(fd, &st) == 0 && S_ISREG(st.st_mode) && st.st_size == 0, "a new memfd is an empty regular file");
    check(ftruncate(fd, SIZE) == 0 && fstat(fd, &st) == 0 && st.st_size == SIZE, "ftruncate sets the size to 1 MiB");
    char link[128] = {0}, path[64];
    snprintf(path, sizeof path, "/proc/self/fd/%d", fd);
    ssize_t k = readlink(path, link, sizeof link - 1);
    check(k > 0 && strstr(link, "memfd:webkern") != NULL, "/proc/self/fd names the memfd (%s)", k > 0 ? link : "nothing");
    char *m = mmap(NULL, SIZE, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    check(m != MAP_FAILED, "mmap the memfd MAP_SHARED");
    if (m == MAP_FAILED) return;
    strcpy(m + 5000, "through the map");
    char buf[32] = {0};
    check(pread(fd, buf, 15, 5000) == 15 && strcmp(buf, "through the map") == 0, "pread sees what the mapping wrote");
    pwrite(fd, "through write", 13, 9000);
    check(memcmp(m + 9000, "through write", 13) == 0, "the mapping sees what pwrite wrote");
    char *p = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_PRIVATE, fd, 4096);
    check(p != MAP_FAILED && memcmp(p + 904, "through the map", 15) == 0, "a MAP_PRIVATE map of the memfd at an offset reads its pages");
    if (p != MAP_FAILED) {
        p[904] = 'X';
        check(m[5000] == 't', "writes to the private map stay private");
        munmap(p, 4096);
    }

    unsigned seals = fcntl(fd, F_GET_SEALS);
    check(seals == 0, "F_GET_SEALS starts at 0 (%#x)", seals);
    check(fcntl(fd, F_ADD_SEALS, F_SEAL_SHRINK) == 0, "F_ADD_SEALS F_SEAL_SHRINK");
    errno = 0;
    check(ftruncate(fd, SIZE / 2) < 0 && errno == EPERM, "F_SEAL_SHRINK stops shrinking");
    check(ftruncate(fd, SIZE * 2) == 0, "F_SEAL_SHRINK still lets it grow");
    check(fcntl(fd, F_ADD_SEALS, F_SEAL_GROW) == 0, "F_ADD_SEALS F_SEAL_GROW");
    errno = 0;
    check(ftruncate(fd, SIZE * 4) < 0 && errno == EPERM, "F_SEAL_GROW stops growing");
    errno = 0;
    check(pwrite(fd, "x", 1, SIZE * 2) < 0 && errno == EPERM, "F_SEAL_GROW stops writes past the end");
    errno = 0;
    check(fcntl(fd, F_ADD_SEALS, F_SEAL_WRITE) < 0 && errno == EBUSY, "F_SEAL_WRITE waits while a writable shared map exists");
    munmap(m, SIZE);
    check(fcntl(fd, F_ADD_SEALS, F_SEAL_WRITE) == 0, "F_SEAL_WRITE once the writable map is gone");
    errno = 0;
    check(write(fd, "x", 1) < 0 && errno == EPERM, "F_SEAL_WRITE stops write");
    check(mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0) == MAP_FAILED, "F_SEAL_WRITE stops writable shared maps");
    char *ro = mmap(NULL, 4096, PROT_READ, MAP_SHARED, fd, 0);
    check(ro != MAP_FAILED, "F_SEAL_WRITE still allows read-only maps");
    if (ro != MAP_FAILED) munmap(ro, 4096);
    check(fcntl(fd, F_ADD_SEALS, F_SEAL_SEAL) == 0, "F_ADD_SEALS F_SEAL_SEAL");
    errno = 0;
    check(fcntl(fd, F_ADD_SEALS, F_SEAL_FUTURE_WRITE) < 0 && errno == EPERM, "F_SEAL_SEAL stops further seals");
    seals = fcntl(fd, F_GET_SEALS);
    check(seals == (F_SEAL_SHRINK | F_SEAL_GROW | F_SEAL_WRITE | F_SEAL_SEAL), "F_GET_SEALS lists all four (%#x)", seals);
    close(fd);

    fd = memfd_create("plain", 0);
    seals = fcntl(fd, F_GET_SEALS);
    check(seals == F_SEAL_SEAL, "a memfd without MFD_ALLOW_SEALING reports F_SEAL_SEAL (%#x)", seals);
    errno = 0;
    check(fcntl(fd, F_ADD_SEALS, F_SEAL_SHRINK) < 0 && errno == EPERM, "and refuses new seals");
    check(!cloexec(fd), "a memfd without MFD_CLOEXEC is inherited across exec");
    close(fd);

    fd = memfd_create("future", MFD_ALLOW_SEALING);
    ftruncate(fd, 4096);
    char *w = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    int fut = fcntl(fd, F_ADD_SEALS, F_SEAL_FUTURE_WRITE);
    if (fut == 0) {
        check(w != MAP_FAILED && (w[0] = 'k', 1), "F_SEAL_FUTURE_WRITE keeps existing writable maps");
        check(mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0) == MAP_FAILED, "F_SEAL_FUTURE_WRITE stops new writable maps");
    } else {
        note("F_SEAL_FUTURE_WRITE not supported (errno %d), Wayland and glib do not need it", errno);
    }
    if (w != MAP_FAILED) munmap(w, 4096);
    close(fd);

    long before = free_kib();
    fd = memfd_create("sparse", MFD_CLOEXEC);
    ftruncate(fd, 256 << 20);
    char *big = mmap(NULL, 256 << 20, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    check(big != MAP_FAILED, "map a 256 MiB memfd");
    if (big != MAP_FAILED) {
        big[0] = 1;
        big[(128 << 20) + 7] = 2;
        big[(256 << 20) - 1] = 3;
        long used = before - free_kib();
        check(used < 8192, "touching 3 pages of a 256 MiB memfd costs %ld KiB", used);
        munmap(big, 256 << 20);
    }
    close(fd);
}

int child_shm(int argc, char **argv) {
    if (argc < 2) return 20;
    int s = atoi(argv[1]);
    int fd = -1, n = 0;
    char buf[16];
    if (recv_fds(s, &fd, &n, 1, buf, sizeof buf, 0, NULL) != 3 || n != 1) return 21;
    struct stat st;
    if (fstat(fd, &st) != 0 || st.st_size != SIZE) return 22;
    char *m = mmap(NULL, SIZE, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    if (m == MAP_FAILED) return 23;
    struct shared *sh = (struct shared *)m;
    if (strcmp(sh->parent_note, "parent was here") != 0) return 24;
    strcpy(sh->child_note, "child was here");
    if (send(s, "seen", 4, 0) != 4) return 25;
    for (int i = 0; i < ROUNDS; i++) {
        while (sem_wait(&sh->to_child) != 0) {}
        atomic_fetch_add(&sh->counter, 1);
        sem_post(&sh->to_parent);
    }
    for (int i = 0; i < SPINS; i++) {
        while (atomic_load(&sh->turn) != 2 * i + 1) {}
        atomic_store(&sh->turn, 2 * i + 2);
    }
    m[SIZE - 1] = 'c';
    return 0;
}

static void memfd_across_exec(void) {
    int s[2];
    socketpair(AF_UNIX, SOCK_SEQPACKET, 0, s);
    fcntl(s[0], F_SETFD, FD_CLOEXEC);
    int fd = memfd_create("between", MFD_CLOEXEC | MFD_ALLOW_SEALING);
    ftruncate(fd, SIZE);
    char *m = mmap(NULL, SIZE, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    if (m == MAP_FAILED) {
        check(0, "map the memfd to share");
        return;
    }
    struct shared *sh = (struct shared *)m;
    sem_init(&sh->to_child, 1, 0);
    sem_init(&sh->to_parent, 1, 0);
    strcpy(sh->parent_note, "parent was here");
    pid_t pid = fork();
    if (pid == 0) {
        char arg[16];
        snprintf(arg, sizeof arg, "%d", s[1]);
        execl(self_path, "webkern", "child", "shm", arg, (char *)NULL);
        _exit(127);
    }
    close(s[1]);
    check(send_fds(s[0], &fd, 1, "map", 3, 0) == 3, "pass the memfd to an exec'd process");
    char buf[8];
    check(recv(s[0], buf, sizeof buf, 0) == 4 && strcmp(sh->child_note, "child was here") == 0, "the other process maps it and its write shows here");
    long t0 = now_ms();
    for (int i = 0; i < ROUNDS; i++) {
        sem_post(&sh->to_child);
        while (sem_wait(&sh->to_parent) != 0) {}
    }
    check(atomic_load(&sh->counter) == ROUNDS, "%d process-shared semaphore round trips through the memfd (%ld ms)", ROUNDS, now_ms() - t0);
    t0 = now_ms();
    int stuck = 0;
    for (int i = 0; i < SPINS && !stuck; i++) {
        atomic_store(&sh->turn, 2 * i + 1);
        long spin = 0;
        while (atomic_load(&sh->turn) != 2 * i + 2)
            if (++spin > 400000000L) stuck = 1;
    }
    check(!stuck, "%d spin handoffs between the two processes (%ld ms)", SPINS, now_ms() - t0);
    int status = -1;
    waitpid(pid, &status, 0);
    check(WIFEXITED(status) && WEXITSTATUS(status) == 0, "the exec'd process saw everything (status %#x)", status);
    check(m[SIZE - 1] == 'c', "its last write is visible after it exits");
    munmap(m, SIZE);
    close(fd);
    close(s[0]);
}

static void posix_shm(void) {
    struct stat st;
    check(stat("/dev/shm", &st) == 0 && S_ISDIR(st.st_mode), "/dev/shm is a folder");
    char name[64];
    snprintf(name, sizeof name, "/webkern-%d", getpid());
    shm_unlink(name);
    int fd = shm_open(name, O_RDWR | O_CREAT | O_EXCL, 0600);
    check(fd >= 0, "shm_open %s O_CREAT|O_EXCL", name);
    if (fd < 0) return;
    check(cloexec(fd), "shm_open sets FD_CLOEXEC");
    errno = 0;
    check(shm_open(name, O_RDWR | O_CREAT | O_EXCL, 0600) < 0 && errno == EEXIST, "a second O_EXCL create gives EEXIST");
    check(ftruncate(fd, 65536) == 0, "ftruncate the shm object");
    char *m = mmap(NULL, 65536, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    check(m != MAP_FAILED, "map the shm object");
    if (m == MAP_FAILED) return;
    strcpy(m + 100, "posix shm");
    char path[96];
    snprintf(path, sizeof path, "/dev/shm%s", name);
    check(stat(path, &st) == 0 && st.st_size == 65536, "the object shows as %s", path);
    pid_t pid = fork();
    if (pid == 0) {
        int f = shm_open(name, O_RDWR, 0);
        if (f < 0) _exit(1);
        char *c = mmap(NULL, 65536, PROT_READ | PROT_WRITE, MAP_SHARED, f, 0);
        if (c == MAP_FAILED || strcmp(c + 100, "posix shm") != 0) _exit(2);
        strcpy(c + 200, "child shm");
        _exit(0);
    }
    int status = -1;
    waitpid(pid, &status, 0);
    check(WIFEXITED(status) && WEXITSTATUS(status) == 0 && strcmp(m + 200, "child shm") == 0, "another process opens it by name and both see each other's writes (status %#x)", status);
    check(shm_unlink(name) == 0, "shm_unlink");
    errno = 0;
    check(shm_open(name, O_RDWR, 0) < 0 && errno == ENOENT, "the name is gone after shm_unlink");
    check(strcmp(m + 100, "posix shm") == 0, "the mapping outlives the name");
    munmap(m, 65536);
    close(fd);
}

static void anon_shared(void) {
    char *m = mmap(NULL, SIZE, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    check(m != MAP_FAILED, "MAP_SHARED|MAP_ANONYMOUS");
    if (m == MAP_FAILED) return;
    struct shared *sh = (struct shared *)m;
    strcpy(sh->child_note, "before fork");
    sem_init(&sh->to_child, 1, 0);
    sem_init(&sh->to_parent, 1, 0);
    atomic_store(&sh->turn, 0);
    pid_t pid = fork();
    if (pid == 0) {
        if (strcmp(sh->child_note, "before fork") != 0) _exit(1);
        while (sem_wait(&sh->to_child) != 0) {}
        if (strcmp(sh->parent_note, "after fork") != 0) _exit(2);
        strcpy(sh->child_note, "child wrote");
        m[SIZE - 4096] = 'z';
        sem_post(&sh->to_parent);
        _exit(0);
    }
    strcpy(sh->parent_note, "after fork");
    sem_post(&sh->to_child);
    struct timespec until;
    clock_gettime(CLOCK_REALTIME, &until);
    until.tv_sec += 5;
    while (sem_timedwait(&sh->to_parent, &until) != 0)
        if (errno != EINTR) break;
    int status = -1;
    if (waitpid(pid, &status, WNOHANG) == 0) {
        kill(pid, SIGKILL);
        waitpid(pid, &status, 0);
    }
    check(strcmp(sh->child_note, "child wrote") == 0 && m[SIZE - 4096] == 'z', "writes cross a fork both ways in MAP_SHARED|MAP_ANONYMOUS (child status %#x)", status);
    check(WIFEXITED(status) && WEXITSTATUS(status) == 0, "the child saw the parent's writes after fork (status %#x)", status);
    munmap(m, SIZE);

    char *priv = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    priv[0] = 'p';
    pid = fork();
    if (pid == 0) {
        priv[0] = 'c';
        _exit(priv[0] == 'c' ? 0 : 1);
    }
    waitpid(pid, &status, 0);
    check(priv[0] == 'p' && WIFEXITED(status) && WEXITSTATUS(status) == 0, "MAP_PRIVATE memory is copied on write across fork");
    munmap(priv, 4096);
}

void test_shm(void) {
    memfd_basics();
    memfd_across_exec();
    posix_shm();
    anon_shared();
}
