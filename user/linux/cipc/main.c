#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <linux/futex.h>
#include <pthread.h>
#include <sched.h>
#include <semaphore.h>
#include <signal.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ipc.h>
#include <sys/mman.h>
#include <sys/prctl.h>
#include <sys/random.h>
#include <sys/resource.h>
#include <sys/sem.h>
#include <sys/shm.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/sysinfo.h>
#include <sys/times.h>
#include <sys/un.h>
#include <sys/wait.h>
#include <sys/xattr.h>
#include <time.h>
#include <unistd.h>

#define ROUNDS 2000
#define GIB (1024UL * 1024 * 1024)

union semun {
    int val;
    struct semid_ds *buf;
    unsigned short *array;
};

struct shared {
    sem_t ping;
    sem_t pong;
    pthread_mutex_t mutex;
    long counter;
    int bounces;
};

static int failures;

/* Which call of a chained check was attempted last. `&&` short-circuits, so the term
   that fails is the one whose name is left in `step`, and a failing check can then say
   which call it died on rather than print whatever errno an earlier step left behind.
   Without this, one verdict line covers four system calls and the row blames the
   wrong one. */
static const char *step;

static const char *step_at(const char *name) {
    step = name;
    return name;
}

#define STEP(name, expr) (step_at(name), (expr))

static int contains(const char *path, const char *want);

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

static int exited_with(pid_t pid, int code) {
    int st = -1;
    if (waitpid(pid, &st, 0) != pid) return 0;
    return WIFEXITED(st) && WEXITSTATUS(st) == code;
}

static void bump(struct shared *s) {
    for (int i = 0; i < ROUNDS; i++) {
        pthread_mutex_lock(&s->mutex);
        long v = s->counter;
        if (i % 64 == 0) sched_yield();
        s->counter = v + 1;
        pthread_mutex_unlock(&s->mutex);
    }
}

static void shared_anon_test(void) {
    int *word = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    pid_t pid = fork();
    if (pid == 0) {
        word[10] = 4242;
        _exit(0);
    }
    check(word != MAP_FAILED && exited_with(pid, 0) && word[10] == 4242, "shared anonymous memory survives fork");

    struct shared *s = mmap(NULL, sizeof *s, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    pthread_mutexattr_t attr;
    pthread_mutexattr_init(&attr);
    pthread_mutexattr_setpshared(&attr, PTHREAD_PROCESS_SHARED);
    int ready = s != MAP_FAILED && pthread_mutex_init(&s->mutex, &attr) == 0 && sem_init(&s->ping, 1, 0) == 0 && sem_init(&s->pong, 1, 0) == 0;
    pid_t kids[2];
    for (int k = 0; k < 2; k++) {
        kids[k] = fork();
        if (kids[k] == 0) {
            bump(s);
            _exit(0);
        }
    }
    bump(s);
    int done = exited_with(kids[0], 0) & exited_with(kids[1], 0);
    check(ready && done && s->counter == 3 * ROUNDS, "process-shared mutex across fork");

    pid = fork();
    if (pid == 0) {
        for (int i = 0; i < 200; i++) {
            sem_wait(&s->ping);
            s->bounces++;
            sem_post(&s->pong);
        }
        _exit(0);
    }
    int order = 1;
    for (int i = 0; i < 200; i++) {
        sem_post(&s->ping);
        sem_wait(&s->pong);
        if (s->bounces != i + 1) order = 0;
    }
    check(exited_with(pid, 0) && order && s->bounces == 200, "process-shared semaphore ping-pong");
    munmap(word, 4096);
    munmap(s, sizeof *s);
}

static int send_fd(int sock, int fd, const char *text) {
    char control[CMSG_SPACE(sizeof(int))];
    memset(control, 0, sizeof control);
    struct iovec iov = {(void *)text, strlen(text)};
    struct msghdr msg = {0};
    msg.msg_iov = &iov;
    msg.msg_iovlen = 1;
    msg.msg_control = control;
    msg.msg_controllen = sizeof control;
    struct cmsghdr *c = CMSG_FIRSTHDR(&msg);
    c->cmsg_level = SOL_SOCKET;
    c->cmsg_type = SCM_RIGHTS;
    c->cmsg_len = CMSG_LEN(sizeof(int));
    memcpy(CMSG_DATA(c), &fd, sizeof fd);
    return sendmsg(sock, &msg, 0) == (ssize_t)strlen(text);
}

static int recv_fd(int sock, char *text, size_t room) {
    char control[CMSG_SPACE(sizeof(int))];
    struct iovec iov = {text, room - 1};
    struct msghdr msg = {0};
    msg.msg_iov = &iov;
    msg.msg_iovlen = 1;
    msg.msg_control = control;
    msg.msg_controllen = sizeof control;
    ssize_t n = recvmsg(sock, &msg, 0);
    if (n < 0) return -1;
    text[n] = 0;
    struct cmsghdr *c = CMSG_FIRSTHDR(&msg);
    if (!c || c->cmsg_type != SCM_RIGHTS) return -1;
    int fd;
    memcpy(&fd, CMSG_DATA(c), sizeof fd);
    return fd;
}

static void memfd_test(void) {
    int sv[2];
    check(socketpair(AF_UNIX, SOCK_SEQPACKET, 0, sv) == 0, "SEQPACKET socketpair");
    pid_t pid = fork();
    if (pid == 0) {
        close(sv[0]);
        char text[64];
        int fd = recv_fd(sv[1], text, sizeof text);
        if (fd < 0 || strcmp(text, "memfd") != 0) _exit(2);
        char *map = mmap(NULL, 8192, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
        if (map == MAP_FAILED || strcmp(map, "from the parent") != 0) _exit(3);
        strcpy(map + 4096, "from the child");
        write(sv[1], "a", 1);
        write(sv[1], "bc", 2);
        _exit(0);
    }
    close(sv[1]);
    int fd = memfd_create("cipc", MFD_CLOEXEC | MFD_ALLOW_SEALING);
    int sized = fd >= 0 && ftruncate(fd, 8192) == 0;
    char *map = mmap(NULL, 8192, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    if (map != MAP_FAILED) strcpy(map, "from the parent");
    check(sized && map != MAP_FAILED && send_fd(sv[0], fd, "memfd"), "memfd sent over SCM_RIGHTS");
    char a[8] = {0}, b[8] = {0};
    ssize_t na = read(sv[0], a, sizeof a), nb = read(sv[0], b, sizeof b);
    check(na == 1 && nb == 2 && a[0] == 'a' && strcmp(b, "bc") == 0, "SEQPACKET keeps message boundaries");
    int done = exited_with(pid, 0);
    check(done && map != MAP_FAILED && strcmp(map + 4096, "from the child") == 0, "memfd mapped in the child is shared");
    check(read(sv[0], a, sizeof a) == 0, "SEQPACKET sees the peer close");
    close(sv[0]);
    check(fcntl(fd, F_ADD_SEALS, F_SEAL_SHRINK | F_SEAL_GROW) == 0 && fcntl(fd, F_GET_SEALS) == (F_SEAL_SHRINK | F_SEAL_GROW) && ftruncate(fd, 4096) < 0 && errno == EPERM, "memfd seals");
    struct stat st;
    check(fstat(fd, &st) == 0 && st.st_size == 8192 && pread(fd, a, 4, 4096) == 4 && memcmp(a, "from", 4) == 0, "memfd read and fstat");
    munmap(map, 8192);
    close(fd);
}

static void shm_open_test(void) {
    shm_unlink("/cipc-test");
    int fd = shm_open("/cipc-test", O_CREAT | O_EXCL | O_RDWR, 0600);
    int sized = fd >= 0 && ftruncate(fd, 4096) == 0;
    int *map = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    pid_t pid = fork();
    if (pid == 0) {
        int again = shm_open("/cipc-test", O_RDWR, 0);
        int *other = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_SHARED, again, 0);
        if (other == MAP_FAILED) _exit(2);
        other[1] = 77;
        _exit(0);
    }
    int done = exited_with(pid, 0);
    check(sized && map != MAP_FAILED && done && map[1] == 77, "shm_open shared between processes");
    struct stat st;
    check(stat("/dev/shm/cipc-test", &st) == 0 && st.st_size == 4096, "/dev/shm stat");
    check(shm_unlink("/cipc-test") == 0 && shm_open("/cipc-test", O_RDWR, 0) < 0 && errno == ENOENT, "shm_unlink");
    check(map[1] == 77, "mapping outlives shm_unlink");
    munmap(map, 4096);
    close(fd);
}

static void dgram_test(void) {
    int sv[2];
    char buf[16];
    int ok = socketpair(AF_UNIX, SOCK_DGRAM, 0, sv) == 0 && send(sv[0], "one", 3, 0) == 3 && send(sv[0], "three", 5, 0) == 5;
    ok = ok && recv(sv[1], buf, 2, 0) == 2 && recv(sv[1], buf, sizeof buf, 0) == 5 && memcmp(buf, "three", 5) == 0;
    check(ok, "SOCK_DGRAM socketpair keeps datagrams");
    close(sv[0]);
    close(sv[1]);

    struct sockaddr_un a = {AF_UNIX}, b = {AF_UNIX}, from;
    strcpy(a.sun_path + 1, "cipc-a");
    strcpy(b.sun_path + 1, "cipc-b");
    socklen_t alen = offsetof(struct sockaddr_un, sun_path) + 1 + 6;
    int x = socket(AF_UNIX, SOCK_DGRAM, 0), y = socket(AF_UNIX, SOCK_DGRAM, 0);
    ok = bind(x, (struct sockaddr *)&a, alen) == 0 && bind(y, (struct sockaddr *)&b, alen) == 0;
    ok = ok && sendto(x, "hello", 5, 0, (struct sockaddr *)&b, alen) == 5;
    socklen_t flen = sizeof from;
    memset(&from, 0, sizeof from);
    ok = ok && recvfrom(y, buf, sizeof buf, 0, (struct sockaddr *)&from, &flen) == 5 && memcmp(buf, "hello", 5) == 0;
    check(ok && flen == alen && memcmp(from.sun_path + 1, "cipc-a", 6) == 0, "bound SOCK_DGRAM sendto and recvfrom");
    check(recv(y, buf, sizeof buf, MSG_DONTWAIT) < 0 && errno == EAGAIN, "empty SOCK_DGRAM gives EAGAIN");
    close(x);
    close(y);
}

static void sysv_shm_test(void) {
    int id = shmget(IPC_PRIVATE, 65536, IPC_CREAT | 0600);
    char *at = shmat(id, NULL, 0);
    pid_t pid = fork();
    if (pid == 0) {
        char *mine = shmat(id, NULL, 0);
        if (mine == (char *)-1) _exit(2);
        strcpy(mine + 60000, "sysv");
        shmdt(mine);
        _exit(0);
    }
    int done = exited_with(pid, 0);
    check(id >= 0 && at != (char *)-1 && done && strcmp(at + 60000, "sysv") == 0, "SysV shared memory between processes");
    struct shmid_ds ds;
    check(shmctl(id, IPC_STAT, &ds) == 0 && ds.shm_segsz == 65536 && ds.shm_nattch == 1, "shmctl IPC_STAT");
    check(shmctl(id, IPC_RMID, NULL) == 0 && at[60000] == 's' && shmdt(at) == 0 && shmat(id, NULL, 0) == (void *)-1, "shmctl IPC_RMID and shmdt");
}

static void sysv_sem_test(void) {
    int id = semget(IPC_PRIVATE, 2, IPC_CREAT | 0600);
    union semun arg = {.val = 0};
    int ready = id >= 0 && semctl(id, 0, SETVAL, arg) == 0 && semctl(id, 1, SETVAL, arg) == 0;
    pid_t pid = fork();
    if (pid == 0) {
        struct sembuf take = {0, -1, 0}, give = {1, 1, 0};
        for (int i = 0; i < 50; i++) {
            if (semop(id, &take, 1) != 0 || semop(id, &give, 1) != 0) _exit(2);
        }
        _exit(0);
    }
    int order = 1;
    for (int i = 0; i < 50; i++) {
        struct sembuf give = {0, 1, 0}, take = {1, -1, 0};
        if (semop(id, &give, 1) != 0 || semop(id, &take, 1) != 0) order = 0;
    }
    check(ready && exited_with(pid, 0) && order, "SysV semaphores between processes");
    struct sembuf wait_zero = {0, -1, IPC_NOWAIT};
    check(semop(id, &wait_zero, 1) < 0 && errno == EAGAIN, "semop IPC_NOWAIT");
    struct timespec t = {0, 50 * 1000 * 1000};
    struct sembuf slow = {0, -1, 0};
    check(semtimedop(id, &slow, 1, &t) < 0 && errno == EAGAIN, "semtimedop times out");
    arg.val = 3;
    check(semctl(id, 1, SETVAL, arg) == 0 && semctl(id, 1, GETVAL) == 3, "semctl SETVAL and GETVAL");
    check(semctl(id, 0, IPC_RMID) == 0 && semop(id, &wait_zero, 1) < 0 && errno == EINVAL, "semctl IPC_RMID");
}

static long free_kb(void) {
    struct sysinfo si;
    sysinfo(&si);
    return (long)(si.freeram * si.mem_unit / 1024);
}

static void reserve_test(void) {
    long before = free_kb();
    char *big = mmap(NULL, 4 * GIB, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_NORESERVE, -1, 0);
    check(big != MAP_FAILED, "4 GB PROT_NONE reservation");
    if (big == MAP_FAILED) return;
    int ok = mprotect(big + GIB, 1 << 20, PROT_READ | PROT_WRITE) == 0 && mprotect(big + 3 * GIB + GIB / 2, 1 << 20, PROT_READ | PROT_WRITE) == 0;
    if (ok) {
        memset(big + GIB, 7, 1 << 20);
        big[3 * GIB + GIB / 2 + 5] = 9;
    }
    ok = ok && big[GIB + 4096] == 7 && big[3 * GIB + GIB / 2 + 5] == 9 && big[3 * GIB + GIB / 2 + 6] == 0;
    check(ok, "parts of the reservation made writable");
    long used = before - free_kb();
    check(used < 8 * 1024, "the reservation costs no memory");
    pid_t pid = fork();
    if (pid == 0) {
        volatile char c = big[2 * GIB];
        (void)c;
        _exit(0);
    }
    int st = 0;
    waitpid(pid, &st, 0);
    check(WIFSIGNALED(st) && WTERMSIG(st) == SIGSEGV, "touching PROT_NONE faults");
    check(madvise(big + GIB, 1 << 20, MADV_DONTNEED) == 0 && big[GIB + 4096] == 0, "MADV_DONTNEED zeroes");
    check(munmap(big, 4 * GIB) == 0, "unmap the reservation");
    char *huge = mmap(NULL, 32 * GIB, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_NORESERVE, -1, 0);
    check(huge != MAP_FAILED && munmap(huge, 32 * GIB) == 0, "32 GB reservation");
}

static void *idle(void *arg) {
    return arg;
}

static void startup_test(void) {
    struct rlimit r;
    int ok = getrlimit(RLIMIT_NOFILE, &r) == 0 && r.rlim_cur >= 1024 && r.rlim_max >= 8192;
    r.rlim_cur = 8192;
    ok = ok && setrlimit(RLIMIT_NOFILE, &r) == 0;
    int fds[1500], n = 0;
    while (ok && n < 1500 && (fds[n] = dup(1)) >= 0) n++;
    check(ok && n == 1500 && fds[n - 1] >= 1500, "RLIMIT_NOFILE raised past 1024");
    while (n > 0) close(fds[--n]);

    pthread_t threads[100];
    int made = 0, why = 0;
    for (; made < 100; made++) {
        if ((why = pthread_create(&threads[made], NULL, idle, NULL)) != 0) break;
    }
    for (int i = 0; i < made; i++) pthread_join(threads[i], NULL);
    if (made != 100) printf("made %d threads, pthread_create gave %d\n", made, why);
    check(made == 100, "100 threads");

    cpu_set_t set;
    CPU_ZERO(&set);
    check(sched_getaffinity(0, sizeof set, &set) == 0 && CPU_COUNT(&set) >= 1 && sched_setaffinity(0, sizeof set, &set) == 0, "sched_getaffinity and sched_setaffinity");
    check(sysconf(_SC_NPROCESSORS_ONLN) >= 1, "sysconf CPU count");

    char name[16] = {0};
    errno = 0;
    check(STEP("prctl PR_SET_NAME", prctl(PR_SET_NAME, "cipc-name") == 0)
          && STEP("prctl PR_GET_NAME", prctl(PR_GET_NAME, name) == 0 && strcmp(name, "cipc-name") == 0)
          && STEP("prctl PR_SET_DUMPABLE", prctl(PR_SET_DUMPABLE, 1) == 0)
          && STEP("prctl PR_SET_NO_NEW_PRIVS", prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) == 0), "prctl");
    /* The raw numbers these calls used to carry were the AArch64 ones: 283 is
       SYS_membarrier on the Pi and SYS_timerfd_create on x86-64, and 293 is SYS_rseq
       there and SYS_pipe2 here. Named, both arches ask for the same call. */
    errno = 0;
    check(syscall(SYS_membarrier, 0, 0) >= 0, "membarrier query");
    errno = 0;
    long rq = syscall(SYS_rseq, NULL, 0, 0, 0);
    int r_err = errno;
    long cq = syscall(SYS_clone3, NULL, 0);
    int c_err = errno;
    if (rq >= 0 || r_err != ENOSYS || cq >= 0 || c_err != ENOSYS) {
        printf("  step: rseq gave %ld (errno %d %s), clone3 gave %ld (errno %d %s)\n",
               rq, r_err, strerror(r_err), cq, c_err, strerror(c_err));
    }
    check(rq < 0 && r_err == ENOSYS && cq < 0 && c_err == ENOSYS, "rseq and clone3 give ENOSYS");
    unsigned char sx[256];
    check(syscall(SYS_statx, AT_FDCWD, "/Applications/cipc.app", 0, 0x7ff, sx) == 0 && *(uint64_t *)(sx + 40) > 0 && (*(uint16_t *)(sx + 28) & S_IFMT) == S_IFREG, "statx");
    stack_t old;
    char rnd[16];
    struct { void *next; long offset; void *pending; } head = {&head, 0, NULL};
    errno = 0;
    check(STEP("sigaltstack", sigaltstack(NULL, &old) == 0 && (old.ss_flags & SS_DISABLE))
          && STEP("getrandom", getrandom(rnd, sizeof rnd, 0) == sizeof rnd)
          && STEP("set_robust_list", syscall(SYS_set_robust_list, &head, sizeof head) == 0),
          "sigaltstack, getrandom and set_robust_list");

    char path[] = "/tmp/cipc-falloc";
    int fd = open(path, O_CREAT | O_TRUNC | O_RDWR, 0600);
    struct stat st;
    check(fd >= 0 && posix_fallocate(fd, 0, 10000) == 0 && fstat(fd, &st) == 0 && st.st_size == 10000, "posix_fallocate");
    close(fd);
    unlink(path);
}

static volatile sig_atomic_t got_usr1;

static void on_usr1(int sig) {
    got_usr1 = sig;
}

static volatile sig_atomic_t got_chld;

static void on_chld(int sig) {
    got_chld = sig;
}

static void more_calls_test(void) {
    char path[] = "/tmp/cipc-sync";
    int fd = open(path, O_CREAT | O_TRUNC | O_RDWR, 0600);
    int p[2];
    int ok = fd >= 0 && write(fd, "data", 4) == 4 && fdatasync(fd) == 0 && fsync(fd) == 0 && syncfs(fd) == 0 && pipe(p) == 0;
    sync();
    ok = ok && sync_file_range(fd, 0, 4, SYNC_FILE_RANGE_WRITE) == 0 && sync_file_range(fd, 0, 4, 8) < 0 && errno == EINVAL;
    ok = ok && sync_file_range(p[0], 0, 0, 0) < 0 && errno == ESPIPE && fdatasync(1000) < 0 && errno == EBADF;
    check(ok, "fdatasync, sync, syncfs and sync_file_range");
    close(fd);
    close(p[0]);
    close(p[1]);
    unlink(path);

    char *m = mmap(NULL, 8192, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    errno = 0;
    ok = STEP("mmap 8 KiB shared", m != MAP_FAILED) && STEP("msync clean", msync(m, 8192, MS_SYNC) == 0)
         && STEP("msync off a page boundary gives EINVAL", msync(m + 1, 4096, MS_ASYNC) < 0 && errno == EINVAL);
    ok = ok && STEP("munmap half", munmap(m + 4096, 4096) == 0)
         && STEP("msync of the unmapped half gives ENOMEM", msync(m, 8192, MS_SYNC) < 0 && errno == ENOMEM);
    check(ok, "msync");
    munmap(m, 4096);

    errno = 0;
    ok = STEP("dup2 to 200", dup2(1, 200) == 200) && STEP("dup2 to 201", dup2(1, 201) == 201)
         && STEP("dup2 to 202", dup2(1, 202) == 202)
         && STEP("close_range(200, 201)", syscall(SYS_close_range, 200, 201, 0) == 0);
    ok = ok && STEP("fcntl 200 closed", fcntl(200, F_GETFD) < 0)
         && STEP("fcntl 201 closed", fcntl(201, F_GETFD) < 0)
         && STEP("fcntl 202 open", fcntl(202, F_GETFD) == 0);
    ok = ok && STEP("close_range(202, ~0U, SET_CLOEXEC)", syscall(SYS_close_range, 202, ~0U, 4) == 0)
         && STEP("fcntl 202 cloexec", fcntl(202, F_GETFD) == FD_CLOEXEC)
         && STEP("close_range(5, 4) gives EINVAL", syscall(SYS_close_range, 5, 4, 0) < 0 && errno == EINVAL);
    check(ok, "close_range");
    close(202);

    struct tms t;
    check(times(&t) > 0, "times");

    siginfo_t si;
    pid_t pid = fork();
    if (pid == 0) _exit(7);
    memset(&si, 0, sizeof si);
    errno = 0;
    ok = STEP("waitid WEXITED|WNOWAIT", waitid(P_PID, pid, &si, WEXITED | WNOWAIT) == 0)
         && STEP("the waited child", si.si_signo == SIGCHLD && si.si_pid == pid && si.si_code == CLD_EXITED && si.si_status == 7);
    ok = ok && STEP("waitid WEXITED", waitid(P_PID, pid, &si, WEXITED) == 0 && si.si_pid == pid)
         && STEP("waitid P_ALL with no child left gives ECHILD", waitid(P_ALL, 0, &si, WEXITED | WNOHANG) < 0 && errno == ECHILD);
    pid = fork();
    if (pid == 0) {
        usleep(100000);
        _exit(3);
    }
    si.si_pid = 1;
    ok = ok && STEP("waitid P_ALL sees nothing", waitid(P_ALL, 0, &si, WEXITED | WNOHANG) == 0 && si.si_pid == 0);
    ok = ok && STEP("waitid the second child", waitid(P_PID, pid, &si, WEXITED) == 0 && si.si_pid == pid && si.si_status == 3);
    check(ok, "waitid");

    struct sigaction sa = {0};
    sa.sa_handler = on_usr1;
    sigaction(SIGUSR1, &sa, NULL);
    sigset_t block, old, none, now;
    sigemptyset(&block);
    sigaddset(&block, SIGUSR1);
    sigprocmask(SIG_BLOCK, &block, &old);
    pid = fork();
    if (pid == 0) {
        usleep(50000);
        kill(getppid(), SIGUSR1);
        _exit(0);
    }
    sigemptyset(&none);
    int r = sigsuspend(&none);
    int e = errno;
    sigprocmask(SIG_BLOCK, NULL, &now);
    check(r == -1 && e == EINTR && got_usr1 == SIGUSR1 && sigismember(&now, SIGUSR1) && exited_with(pid, 0), "sigsuspend");
    sigprocmask(SIG_SETMASK, &old, NULL);

    struct sigaction sc = {0};
    sc.sa_handler = on_chld;
    sigaction(SIGCHLD, &sc, NULL);
    pid = fork();
    if (pid == 0) {
        usleep(50000);
        _exit(4);
    }
    int st = 0;
    pid_t w = waitpid(pid, &st, 0);
    check(w == pid && WIFEXITED(st) && WEXITSTATUS(st) == 4 && got_chld == SIGCHLD, "waitpid with a SIGCHLD handler");
    signal(SIGCHLD, SIG_DFL);
}

static void file_map_test(const char *dir, const char *label) {
    char path[256], what[256], buf[32] = {0};
    snprintf(path, sizeof path, "%s/cipc-map", dir);
    int fd = open(path, O_CREAT | O_TRUNC | O_RDWR, 0600);
    int ok = fd >= 0 && ftruncate(fd, 8192) == 0;
    char *map = ok ? mmap(NULL, 8192, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0) : MAP_FAILED;
    ok = map != MAP_FAILED;
    if (ok) memcpy(map + 100, "through the map", 15);
    ok = ok && pread(fd, buf, 15, 100) == 15 && memcmp(buf, "through the map", 15) == 0;
    snprintf(what, sizeof what, "%s: read sees writes through a shared file mapping", label);
    check(ok, what);
    ok = ok && pwrite(fd, "by pwrite", 9, 5000) == 9 && memcmp(map + 5000, "by pwrite", 9) == 0;
    snprintf(what, sizeof what, "%s: the mapping sees pwrite", label);
    check(ok, what);
    int ro = open(path, O_RDONLY);
    char *view = mmap(NULL, 8192, PROT_READ, MAP_SHARED, ro, 0);
    ok = ok && view != MAP_FAILED && memcmp(view + 100, "through the map", 15) == 0;
    if (ok) map[200] = 'x';
    ok = ok && view[200] == 'x' && mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_SHARED, ro, 0) == MAP_FAILED && errno == EACCES;
    snprintf(what, sizeof what, "%s: two mappings of one file share pages", label);
    check(ok, what);
    pid_t pid = fork();
    if (pid == 0) {
        int f = open(path, O_RDWR);
        char *m = mmap(NULL, 8192, PROT_READ | PROT_WRITE, MAP_SHARED, f, 0);
        if (m == MAP_FAILED || m[200] != 'x') _exit(2);
        strcpy(m + 6000, "from the child");
        _exit(0);
    }
    ok = ok && exited_with(pid, 0) && strcmp(map + 6000, "from the child") == 0;
    snprintf(what, sizeof what, "%s: another process's mapping of the file is shared", label);
    check(ok, what);
    ok = ok && msync(map, 8192, MS_SYNC) == 0;
    if (view != MAP_FAILED) munmap(view, 8192);
    close(ro);
    if (ok) map[7000] = 'z';
    ok = ok && munmap(map, 8192) == 0 && close(fd) == 0;
    fd = open(path, O_RDONLY);
    ok = ok && pread(fd, buf, 1, 7000) == 1 && buf[0] == 'z' && pread(fd, buf, 14, 6000) == 14 && memcmp(buf, "from the child", 14) == 0;
    close(fd);
    snprintf(what, sizeof what, "%s: msync and munmap write the file", label);
    check(ok, what);
    unlink(path);

    snprintf(path, sizeof path, "%s/cipc-map-shm", dir);
    fd = open(path, O_CREAT | O_TRUNC | O_RDWR, 0644);
    ok = fd >= 0 && ftruncate(fd, 3) == 0 && pwrite(fd, "", 1, 32767) == 1;
    char *shm = ok ? mmap(NULL, 32768, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0) : MAP_FAILED;
    ok = shm != MAP_FAILED && shm[0] == 0 && sem_init((sem_t *)shm, 1, 0) == 0;
    pid = fork();
    if (pid == 0) {
        int f = open(path, O_RDWR);
        char *m = mmap(NULL, 32768, PROT_READ | PROT_WRITE, MAP_SHARED, f, 0);
        if (m == MAP_FAILED) _exit(2);
        usleep(50000);
        strcpy(m + 20000, "posted");
        sem_post((sem_t *)m);
        _exit(0);
    }
    ok = ok && sem_wait((sem_t *)shm) == 0 && strcmp(shm + 20000, "posted") == 0 && exited_with(pid, 0);
    struct stat st;
    ok = ok && fstat(fd, &st) == 0 && st.st_size == 32768;
    snprintf(what, sizeof what, "%s: a semaphore in a shared file mapping works across processes", label);
    check(ok, what);
    snprintf(what, sizeof what, "%s/cipc-map-shm", dir);
    ok = ok && contains("/proc/self/maps", what);
    snprintf(what, sizeof what, "%s: /proc/self/maps names the mapped file", label);
    check(ok, what);
    if (shm != MAP_FAILED) munmap(shm, 32768);
    close(fd);
    unlink(path);
}

static void *futex_waiter(void *arg) {
    int *w = arg;
    struct timespec ts = {10, 0};
    while (__atomic_load_n(w, __ATOMIC_ACQUIRE) == 0) {
        if (syscall(SYS_futex, w, FUTEX_WAIT, 0, &ts, NULL, 0) < 0 && errno == ETIMEDOUT) return (void *)1;
    }
    return NULL;
}

static int *shared_word(const char *path, int create) {
    int fd = path[0] == '/' && strncmp(path, "/tmp", 4) == 0 ? open(path, (create ? O_CREAT | O_TRUNC : 0) | O_RDWR, 0600) : shm_open(path, (create ? O_CREAT : 0) | O_RDWR, 0600);
    if (fd < 0 || (create && ftruncate(fd, 4096) != 0)) return NULL;
    int *w = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    close(fd);
    return w == MAP_FAILED ? NULL : w;
}

static int *open_word(const char *path) {
    for (int i = 0; i < 50; i++) {
        int *w = shared_word(path, 0);
        if (w) return w;
        usleep(100000);
    }
    return NULL;
}

static int futex_wake_role(void) {
    usleep(500000);
    int *a = open_word("/tmp/cipc-futex"), *b = open_word("/cipc-futex");
    if (!a || !b) return 2;
    __atomic_store_n(a + 16, 1, __ATOMIC_RELEASE);
    __atomic_store_n(b + 16, 1, __ATOMIC_RELEASE);
    syscall(SYS_futex, a + 16, FUTEX_WAKE, 1, NULL, NULL, 0);
    syscall(SYS_futex, b + 16, FUTEX_WAKE, 1, NULL, NULL, 0);
    return 0;
}

static int futex_hold_role(void) {
    int *a = shared_word("/tmp/cipc-futex", 1), *b = shared_word("/cipc-futex", 1);
    pthread_t ta, tb;
    void *ra = (void *)1, *rb = (void *)1;
    struct timespec t0, t1;
    clock_gettime(CLOCK_MONOTONIC, &t0);
    int ok = a && b && pthread_create(&ta, NULL, futex_waiter, a + 16) == 0 && pthread_create(&tb, NULL, futex_waiter, b + 16) == 0;
    if (ok) {
        pthread_join(ta, &ra);
        pthread_join(tb, &rb);
    }
    clock_gettime(CLOCK_MONOTONIC, &t1);
    long ms = (t1.tv_sec - t0.tv_sec) * 1000 + (t1.tv_nsec - t0.tv_nsec) / 1000000;
    unlink("/tmp/cipc-futex");
    shm_unlink("/cipc-futex");
    check(ok && ra == NULL && rb == NULL && ms >= 200 && ms < 9000, "futex wake from another program");
    return failures ? 1 : 0;
}

static int recv_cred(int sock, struct ucred *cred) {
    char data[8];
    union {
        struct cmsghdr h;
        char room[CMSG_SPACE(sizeof(struct ucred))];
    } c;
    struct iovec iov = {data, sizeof data};
    struct msghdr m = {0};
    m.msg_iov = &iov;
    m.msg_iovlen = 1;
    m.msg_control = c.room;
    m.msg_controllen = sizeof c.room;
    if (recvmsg(sock, &m, 0) < 0) return -1;
    struct cmsghdr *h = CMSG_FIRSTHDR(&m);
    if (!h) return 0;
    if (h->cmsg_level != SOL_SOCKET || h->cmsg_type != SCM_CREDENTIALS || h->cmsg_len != CMSG_LEN(sizeof(struct ucred))) return -1;
    memcpy(cred, CMSG_DATA(h), sizeof *cred);
    return 1;
}

static int send_cred(int sock, struct ucred cred) {
    union {
        struct cmsghdr h;
        char room[CMSG_SPACE(sizeof(struct ucred))];
    } c;
    memset(&c, 0, sizeof c);
    struct iovec iov = {"c", 1};
    struct msghdr m = {0};
    m.msg_iov = &iov;
    m.msg_iovlen = 1;
    m.msg_control = c.room;
    m.msg_controllen = sizeof c.room;
    struct cmsghdr *h = CMSG_FIRSTHDR(&m);
    h->cmsg_level = SOL_SOCKET;
    h->cmsg_type = SCM_CREDENTIALS;
    h->cmsg_len = CMSG_LEN(sizeof cred);
    memcpy(CMSG_DATA(h), &cred, sizeof cred);
    return sendmsg(sock, &m, 0) == 1;
}

static void cheap_extras_test(void) {
    int sv[2], on = 1, v = 0;
    socklen_t vl = sizeof v;
    struct ucred me = {getpid(), getuid(), getgid()}, got = {0};
    int ok = socketpair(AF_UNIX, SOCK_DGRAM, 0, sv) == 0 && send(sv[0], "a", 1, 0) == 1 && recv_cred(sv[1], &got) == 0;
    ok = ok && setsockopt(sv[1], SOL_SOCKET, SO_PASSCRED, &on, sizeof on) == 0 && getsockopt(sv[1], SOL_SOCKET, SO_PASSCRED, &v, &vl) == 0 && v == 1;
    ok = ok && send(sv[0], "b", 1, 0) == 1 && recv_cred(sv[1], &got) == 1 && got.pid == me.pid && got.uid == me.uid && got.gid == me.gid;
    ok = ok && send_cred(sv[0], me) && recv_cred(sv[1], &got) == 1 && got.pid == me.pid;
    struct ucred other = {me.pid, 1000, 1000};
    ok = ok && send_cred(sv[0], other) && recv_cred(sv[1], &got) == 1 && got.uid == 1000 && got.gid == 1000;
    pid_t pid = fork();
    if (pid == 0) _exit(send(sv[0], "d", 1, 0) == 1 ? 0 : 2);
    ok = ok && exited_with(pid, 0) && recv_cred(sv[1], &got) == 1 && got.pid == pid && got.uid == me.uid;
    close(sv[0]);
    close(sv[1]);
    ok = ok && socketpair(AF_UNIX, SOCK_STREAM, 0, sv) == 0 && setsockopt(sv[0], SOL_SOCKET, SO_PASSCRED, &on, sizeof on) == 0;
    ok = ok && send(sv[1], "c", 1, 0) == 1 && recv_cred(sv[0], &got) == 1 && got.pid == me.pid && got.uid == me.uid;
    close(sv[0]);
    close(sv[1]);
    check(ok, "SO_PASSCRED and SCM_CREDENTIALS");

    int fd = shm_open("/cipc-list", O_CREAT | O_RDWR, 0600);
    DIR *d = opendir("/dev/shm");
    struct dirent *e;
    int found = 0;
    while (d && (e = readdir(d))) found |= strcmp(e->d_name, "cipc-list") == 0;
    if (d) closedir(d);
    check(fd >= 0 && found, "/dev/shm lists shm_open names");
    close(fd);
    shm_unlink("/cipc-list");

    fd = memfd_create("seal", MFD_ALLOW_SEALING);
    char *m = fd >= 0 && ftruncate(fd, 4096) == 0 ? mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0) : MAP_FAILED;
    ok = m != MAP_FAILED && fcntl(fd, F_ADD_SEALS, F_SEAL_WRITE) < 0 && errno == EBUSY;
    ok = ok && munmap(m, 4096) == 0 && fcntl(fd, F_ADD_SEALS, F_SEAL_WRITE) == 0 && mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0) == MAP_FAILED;
    ok = ok && write(fd, "x", 1) < 0 && errno == EPERM && mmap(NULL, 4096, PROT_READ, MAP_SHARED, fd, 0) != MAP_FAILED;
    check(ok, "F_SEAL_WRITE waits for writable mappings");
    close(fd);

    char x[8];
    check(getxattr("/tmp", "user.cipc", x, sizeof x) < 0 && errno == ENOTSUP, "getxattr gives ENOTSUP");
}

typedef int (*jit_fn)(int);

static void *jit_call(void *arg) {
    return (void *)(long)((jit_fn)arg)(41);
}

static int jit_load(uint32_t *code, uint32_t insn) {
    if (mprotect(code, 4096, PROT_READ | PROT_WRITE) != 0) return 0;
#if defined(__aarch64__)
    code[0] = insn;
    code[1] = 0xd65f03c0;
#else
    // x86-64: lea rax, [rdi + insn] is 48 8D 47 insn (REX.W, LEA, the
    // ModRM 01 000 111, the 8-bit displacement), two nops, ret, a
    // filler nop: the eight bytes are word zero then word one.
    code[0] = 0x00478D48 | (insn << 24);
    code[1] = 0x90C39090;
#endif
    if (mprotect(code, 4096, PROT_READ | PROT_EXEC) != 0) return 0;
    __builtin___clear_cache((char *)code, (char *)(code + 2));
    return 1;
}

static void jit_test(void) {
    uint32_t *code = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
#if defined(__aarch64__)
    int ok = code != MAP_FAILED && jit_load(code, 0x11000400) && ((jit_fn)code)(41) == 42;
    check(ok, "JIT code runs after mprotect and __clear_cache");
    ok = ok && jit_load(code, 0x11000800) && ((jit_fn)code)(41) == 43;
#else
    int ok = code != MAP_FAILED && jit_load(code, 1) && ((jit_fn)code)(41) == 42;
    check(ok, "JIT code runs after mprotect and __clear_cache");
    ok = ok && jit_load(code, 2) && ((jit_fn)code)(41) == 43;
#endif
    pthread_t t;
    void *got = NULL;
    ok = ok && pthread_create(&t, NULL, jit_call, code) == 0 && pthread_join(t, &got) == 0 && (long)got == 43;
    check(ok, "rewritten JIT code runs on every thread");
    check(mprotect(code, 4096, PROT_READ | PROT_WRITE | PROT_EXEC) < 0 && errno == EACCES, "write with execute still refused");
    char *fresh = mmap(NULL, 4096, PROT_READ | PROT_EXEC, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (fresh != MAP_FAILED) __builtin___clear_cache(fresh, fresh + 256);
    check(fresh != MAP_FAILED, "cache maintenance on an untouched executable page");
    if (code != MAP_FAILED) munmap(code, 4096);
    if (fresh != MAP_FAILED) munmap(fresh, 4096);
}

static int contains(const char *path, const char *want) {
    static char text[65536];
    int fd = open(path, O_RDONLY);
    if (fd < 0) return 0;
    ssize_t n, got = 0;
    while ((n = read(fd, text + got, sizeof text - 1 - got)) > 0) got += n;
    close(fd);
    text[got] = 0;
    return strstr(text, want) != NULL;
}

static int mapped_as(unsigned long at, const char *perms) {
    FILE *f = fopen("/proc/self/maps", "r");
    char row[512], p[8];
    unsigned long start, end;
    int found = 0;
    while (f && fgets(row, sizeof row, f)) {
        if (sscanf(row, "%lx-%lx %7s", &start, &end, p) == 3 && start <= at && at < end && strcmp(p, perms) == 0) found = 1;
    }
    if (f) fclose(f);
    return found;
}

static void proc_test(void) {
    char *mark = mmap(NULL, 3 * 4096, PROT_READ, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    check(contains("/proc/self/maps", "[stack]") && mapped_as((unsigned long)mark + 4096, "r--p"), "/proc/self/maps");
    char exe[256] = {0};
    check(readlink("/proc/self/exe", exe, sizeof exe - 1) > 0 && strstr(exe, "cipc") != NULL, "/proc/self/exe");
    check(contains("/proc/self/status", "VmRSS:"), "/proc/self/status");
    check(contains("/proc/cpuinfo", "processor"), "/proc/cpuinfo");
    check(contains("/sys/devices/system/cpu/online", "0-"), "/sys/devices/system/cpu/online");
    munmap(mark, 3 * 4096);
}

int main(int argc, char **argv) {
    setvbuf(stdout, NULL, _IONBF, 0);
    if (argc > 1 && strcmp(argv[1], "futex-wake") == 0) return futex_wake_role();
    if (argc > 1 && strcmp(argv[1], "futex-hold") == 0) return futex_hold_role();
    if (argc > 1 && strcmp(argv[1], "map") == 0) {
        for (int i = 2; i < argc; i++) file_map_test(argv[i], argv[i]);
        return failures ? 1 : 0;
    }
    shared_anon_test();
    memfd_test();
    shm_open_test();
    dgram_test();
    sysv_shm_test();
    sysv_sem_test();
    reserve_test();
    startup_test();
    proc_test();
    more_calls_test();
    file_map_test("/tmp", "ramfs");
    const char *home = getenv("HOME");
    if (home && strncmp(home, "/tmp", 4) != 0) file_map_test(home, "home");
    cheap_extras_test();
    jit_test();
    if (failures) {
        printf("cipc: %d failed\n", failures);
        return 1;
    }
    printf("cipc ok\n");
    return 0;
}
