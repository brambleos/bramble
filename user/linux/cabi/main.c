// The numbers and structures a program and the kernel have to agree on, asked
// for with the bare system calls. A C library often takes another road (utime
// through utimensat, time through the vDSO), so a wrong one can hide for long.
#define _GNU_SOURCE
#include <elf.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <netinet/in.h>
#include <poll.h>
#include <pthread.h>
#include <semaphore.h>
#include <setjmp.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/mman.h>
#include <sys/msg.h>
#include <sys/prctl.h>
#include <sys/resource.h>
#include <sys/sem.h>
#include <sys/sendfile.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/statvfs.h>
#include <sys/syscall.h>
#include <sys/time.h>
#include <sys/uio.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

enum { MB = 1 << 20, RW = PROT_READ | PROT_WRITE };

static int failures;

static void check(int good, const char *what) {
    int e = errno;
    printf("%s %s", good ? "ok" : "FAIL", what);
    if (!good) printf(" (errno %d)", e);
    printf("\n");
    if (!good) failures++;
}

static int refused(long r, int why) {
    return r == -1 && errno == why;
}

static void vectors(void) {
    static struct iovec v[IOV_MAX + 1];
    static char out[IOV_MAX + 1], in[IOV_MAX + 1];
    for (int i = 0; i <= IOV_MAX; i++) {
        out[i] = 'a' + i % 26;
        v[i] = (struct iovec){&out[i], 1};
    }
    char name[] = "/tmp/cabi-XXXXXX";
    int f = mkstemp(name);
    check(writev(f, v, IOV_MAX) == IOV_MAX, "writev takes IOV_MAX pieces");
    check(refused(writev(f, v, IOV_MAX + 1), EINVAL), "and refuses one more");
    for (int i = 0; i <= IOV_MAX; i++) v[i].iov_base = &in[i];
    lseek(f, 0, SEEK_SET);
    check(readv(f, v, IOV_MAX) == IOV_MAX && !memcmp(in, out, IOV_MAX), "readv gives them back");
    check(refused(readv(f, v, IOV_MAX + 1), EINVAL), "and refuses one more");
    close(f);
    unlink(name);
}

static volatile uintptr_t handler_at;
static void on_usr1(int sig) {
    char here;
    (void)sig;
    handler_at = (uintptr_t)&here;
}

static void signal_stack(void) {
    // Room for what the library calls the smallest stack, with a page that may
    // not be touched below it.
    char *m = mmap(0, 16384, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    mprotect(m, 4096, PROT_NONE);
    stack_t s = {.ss_sp = m + 4096, .ss_size = MINSIGSTKSZ}, off = {.ss_flags = SS_DISABLE};
    check(sigaltstack(&s, 0) == 0, "a signal stack of MINSIGSTKSZ bytes");
    struct sigaction a = {.sa_handler = on_usr1, .sa_flags = SA_ONSTACK};
    sigaction(SIGUSR1, &a, 0);
    raise(SIGUSR1);
    check(handler_at > (uintptr_t)s.ss_sp && handler_at < (uintptr_t)s.ss_sp + s.ss_size, "a handler runs on it");
    s.ss_size = 1024;
    check(refused(sigaltstack(&s, 0), ENOMEM), "one of 1 KB is refused");
    sigaltstack(&off, 0);
    munmap(m, 16384);
}

static void open_flags(void) {
    mkdir("/tmp/cabi-dir", 0700);
    symlink("/tmp/cabi-dir", "/tmp/cabi-link");
    int f = open("/tmp/cabi-file", O_CREAT | O_RDWR, 0600);
    check(f >= 0, "a file");
    check(refused(open("/tmp/cabi-file", O_RDONLY | O_DIRECTORY), ENOTDIR), "O_DIRECTORY refuses a file");
    check(refused(open("/tmp/cabi-link", O_RDONLY | O_NOFOLLOW), ELOOP), "O_NOFOLLOW refuses a link");
    int d = open("/tmp/cabi-link", O_RDONLY | O_DIRECTORY);
    check(d >= 0 && (fcntl(d, F_GETFL) & O_NOFOLLOW) == 0, "O_DIRECTORY takes a link to a folder");
    close(d);
    check(fcntl(f, F_SETFL, O_APPEND | O_NONBLOCK) == 0 && (fcntl(f, F_GETFL) & (O_ACCMODE | O_APPEND | O_NONBLOCK)) == (O_RDWR | O_APPEND | O_NONBLOCK),
          "F_SETFL and F_GETFL");
    char b[8] = {0};
    write(f, "one", 3);
    lseek(f, 0, SEEK_SET);
    write(f, "two", 3);
    check(pread(f, b, 7, 0) == 6 && !strcmp(b, "onetwo"), "O_APPEND set later holds for the next write");
    fcntl(f, F_SETFL, 0);
    lseek(f, 0, SEEK_SET);
    write(f, "six", 3);
    check(pread(f, b, 7, 0) == 6 && !strcmp(b, "sixtwo"), "and stops when it is taken away");
    close(f);
    unlink("/tmp/cabi-link");
    rmdir("/tmp/cabi-dir");
}

// What a descriptor may do is fixed when it is opened.
static void one_way(void) {
    char b[8] = "";
    int in = open("/tmp/cabi-file", O_RDONLY), out = open("/tmp/cabi-file", O_WRONLY), p[2];
    pipe(p);
    check((fcntl(out, F_GETFL) & O_ACCMODE) == O_WRONLY && (fcntl(in, F_GETFL) & O_ACCMODE) == O_RDONLY, "F_GETFL knows the two ways apart");
    check(refused(read(out, b, 4), EBADF), "a file opened for writing is not read");
    check(refused(pread(out, b, 4, 0), EBADF), "nor with pread");
    check(refused(sendfile(p[1], out, 0, 4), EBADF), "nor with sendfile");
    check(mmap(0, 4096, PROT_READ, MAP_PRIVATE, out, 0) == MAP_FAILED && errno == EACCES, "nor with mmap");
    check(mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED, out, 0) == MAP_FAILED && errno == EACCES, "nor with a shared mmap");
    check(write(out, "one", 3) == 3, "it is written");
    check(refused(write(in, "two", 3), EBADF), "and one opened for reading is not");
    check(read(in, b, 3) == 3 && !strcmp(b, "one"), "but read");
    close(in);
    close(out);
    close(p[0]);
    close(p[1]);
}

// A file this user may write but not read, or read but not write.
static void permissions(void) {
    unlink("/tmp/cabi-mode");
    int f = open("/tmp/cabi-mode", O_RDWR | O_CREAT | O_EXCL, 0400);
    char b[8] = "";
    check(f >= 0 && write(f, "one", 3) == 3 && pread(f, b, 3, 0) == 3, "whoever makes a file may use it, whatever mode it gets");
    close(f);
    pid_t child = fork();
    if (!child) {
        int bad = 0;
        if (!getuid()) bad |= setresgid(1000, 1000, 1000) || setresuid(1000, 1000, 1000) || geteuid() != 1000;
        unlink("/tmp/cabi-own");
        f = open("/tmp/cabi-own", O_RDWR | O_CREAT | O_EXCL, 0600);
        bad |= f < 0;
        fchmod(f, 0200);
        bad |= !refused(open("/tmp/cabi-own", O_RDONLY), EACCES) << 1;
        bad |= !refused(open("/tmp/cabi-own", O_RDWR), EACCES) << 2;
        int w = open("/tmp/cabi-own", O_WRONLY);
        bad |= (w < 0) << 3;
        bad |= !refused(read(w, b, 1), EBADF) << 4;
        fchmod(f, 0400);
        bad |= !refused(open("/tmp/cabi-own", O_RDWR), EACCES) << 5;
        bad |= !refused(open("/tmp/cabi-own", O_WRONLY), EACCES) << 6;
        unlink("/tmp/cabi-own");
        _exit(bad);
    }
    int st = -1;
    waitpid(child, &st, 0);
    if (st) printf("  child status %#x\n", st);
    check(st == 0, "a file that may not be read is not opened for reading and writing");
    unlink("/tmp/cabi-mode");
}

static char state_of(pid_t pid) {
    char name[64], line[512] = "", *end;
    snprintf(name, sizeof name, "/proc/%d/stat", (int)pid);
    int f = open(name, O_RDONLY);
    if (f < 0) return '?';
    read(f, line, sizeof line - 1);
    close(f);
    end = strrchr(line, ')');
    return end ? end[2] : '?';
}

// Each kind of wait, looked at twenty times over two seconds.
static void states(void) {
    const char *names[] = {"a process asleep in nanosleep shows S", "in poll", "in a read of an empty pipe", "and one that works shows R"};
    for (int kind = 0; kind < 4; kind++) {
        int p[2];
        pipe(p);
        pid_t child = fork();
        if (!child) {
            struct pollfd one = {p[0], POLLIN, 0};
            char c;
            for (;;) {
                if (kind == 0) sleep(30);
                if (kind == 1) poll(&one, 1, 30000);
                if (kind == 2) read(p[0], &c, 1);
            }
        }
        usleep(400000);
        int running = 0;
        for (int i = 0; i < 20; i++) {
            running += state_of(child) == 'R';
            usleep(100000);
        }
        if (running && running < 20) printf("  %d of 20 looks said R\n", running);
        // A poll wakes now and then to look again, and on a busy host that takes long enough to be seen.
        check(kind == 3 ? running >= 15 : running <= 8, names[kind]);
        kill(child, SIGKILL);
        waitpid(child, 0, 0);
        close(p[0]);
        close(p[1]);
    }
}

static void semaphores(void) {
    int id = semget(IPC_PRIVATE, 3, 0640);
    struct semid_ds about = {0};
    union { int val; struct semid_ds *buf; } arg = {.buf = &about};
    time_t now = time(0);
    check(id >= 0 && semctl(id, 0, IPC_STAT, arg) == 0, "the state of a semaphore set");
    check(about.sem_nsems == 3 && (about.sem_perm.mode & 0777) == 0640 && about.sem_perm.uid == geteuid() && about.sem_perm.gid == getegid()
              && about.sem_otime == 0 && labs(about.sem_ctime - now) < 5, "every field is where the header says");
    semctl(id, 0, IPC_RMID, arg);

    sem_unlink("/cabi-a");
    sem_unlink("/cabi-b");
    sem_t *a = sem_open("/cabi-a", O_CREAT | O_EXCL, 0600, 1);
    check(a != SEM_FAILED, "a named semaphore");
    if (a == SEM_FAILED) return;
    check(sem_open("/cabi-a", O_CREAT | O_EXCL, 0600, 1) == SEM_FAILED && errno == EEXIST, "its name is taken once");
    sem_t *b = sem_open("/cabi-a", 0);
    int n = -1;
    check(b != SEM_FAILED && sem_wait(a) == 0 && sem_getvalue(b, &n) == 0 && n == 0, "opened again it is the same one");
    // musl names the file as the semaphore; glibc puts "sem." in front.
    check(refused(link("/dev/shm/cabi-a", "/tmp/cabi-a"), EXDEV), "it has no second name on another file system");
    check(rename("/dev/shm/cabi-a", "/dev/shm/cabi-b") == 0, "it is renamed");
    check(sem_open("/cabi-a", 0) == SEM_FAILED && errno == ENOENT, "and the old name is gone");
    check(sem_unlink("/cabi-b") == 0, "the new one is there");
    sem_close(a);
}

// GETNCNT and GETZCNT count the tasks blocked on a semaphore: the ones that
// want its value to rise, and the ones that want it zero (semctl(2)).
static void nothing(int sig) { (void)sig; }

static void sem_waiters(void) {
    int id = semget(IPC_PRIVATE, 2, 0600);
    check(id >= 0, "a set for the waiter counts");
    if (id < 0) return;
    union { int val; struct semid_ds *buf; } arg = {0};
    pid_t child = fork();
    check(child >= 0, "a child to block");
    if (child == 0) {
        struct sembuf op = {.sem_num = 0, .sem_op = -1, .sem_flg = 0};
        _exit(semop(id, &op, 1) == 0 ? 0 : 1);
    }
    for (int i = 0; i < 200 && semctl(id, 0, GETNCNT, 0) < 1; i++) usleep(10000);
    check(semctl(id, 0, GETNCNT, 0) == 1, "GETNCNT counts the waiter that wants a rise");
    check(semctl(id, 0, GETZCNT, 0) == 0, "GETZCNT does not count it");
    check(semctl(id, 1, GETNCNT, 0) == 0, "another semaphore counts none");
    arg.val = 1;
    check(semctl(id, 0, SETVAL, arg) == 0, "the set rises");
    check(waitpid(child, 0, 0) == child, "and the waiter goes through");
    check(semctl(id, 0, GETNCNT, 0) == 0, "and its count is gone");

    arg.val = 1;
    semctl(id, 1, SETVAL, arg);
    child = fork();
    if (child == 0) {
        struct sembuf op = {.sem_num = 1, .sem_op = 0, .sem_flg = 0};
        _exit(semop(id, &op, 1) == 0 ? 0 : 1);
    }
    for (int i = 0; i < 200 && semctl(id, 1, GETZCNT, 0) < 1; i++) usleep(10000);
    check(semctl(id, 1, GETZCNT, 0) == 1, "GETZCNT counts the waiter that wants zero");
    check(semctl(id, 1, GETNCNT, 0) == 0, "GETNCNT does not count it");
    struct sembuf down = {.sem_num = 1, .sem_op = -1, .sem_flg = 0};
    check(semop(id, &down, 1) == 0, "the parent takes the value it waits for");
    check(waitpid(child, 0, 0) == child, "and the waiter goes through");

    // A waiter that is killed before its semaphore moves does not count.
    child = fork();
    if (child == 0) {
        struct sembuf op = {.sem_num = 0, .sem_op = -1, .sem_flg = 0};
        _exit(semop(id, &op, 1) == 0 ? 0 : 1);
    }
    for (int i = 0; i < 200 && semctl(id, 0, GETNCNT, 0) < 1; i++) usleep(10000);
    check(semctl(id, 0, GETNCNT, 0) == 1, "a waiter blocks on a semaphore that will not rise");
    kill(child, SIGKILL);
    waitpid(child, 0, 0);
    check(semctl(id, 0, GETNCNT, 0) == 0, "and a waiter that died does not count");

    // Nor does one that a signal called away, while its process lives on.
    child = fork();
    if (child == 0) {
        struct sigaction a = {.sa_handler = nothing};
        sigaction(SIGUSR2, &a, 0);
        struct sembuf op = {.sem_num = 0, .sem_op = -1, .sem_flg = 0};
        if (semop(id, &op, 1) != -1 || errno != EINTR) _exit(1);
        pause();
        _exit(0);
    }
    for (int i = 0; i < 200 && semctl(id, 0, GETNCNT, 0) < 1; i++) usleep(10000);
    check(semctl(id, 0, GETNCNT, 0) == 1, "a waiter for a signal to call away");
    kill(child, SIGUSR2);
    for (int i = 0; i < 100 && semctl(id, 0, GETNCNT, 0) > 0; i++) usleep(10000);
    check(semctl(id, 0, GETNCNT, 0) == 0, "and it does not count any more");
    int status = 0;
    usleep(50000);
    kill(child, SIGUSR2);
    check(waitpid(child, &status, 0) == child && status == 0, "its semop said EINTR");
    semctl(id, 0, IPC_RMID, arg);
}

// Realtime signals wait in a queue, in order and with their values; the others
// only once. Asked for in a program of one thread and in one of two.
static volatile int got, in_order, ordinary;

static void queued(int sig, siginfo_t *si, void *ctx) {
    (void)ctx;
    if (sig == SIGUSR1) ordinary++;
    else in_order += si->si_value.sival_int == got++;
}

static void *idle_thread(void *p) {
    sem_wait(p);
    return 0;
}

static void signal_queue(void) {
    struct sigaction a = {.sa_sigaction = queued, .sa_flags = SA_SIGINFO};
    sigaction(SIGRTMIN, &a, 0);
    sigaction(SIGUSR1, &a, 0);
    sigset_t block, old;
    sigemptyset(&block);
    sigaddset(&block, SIGRTMIN);
    sigaddset(&block, SIGUSR1);
    for (int threads = 1; threads <= 2; threads++) {
        sem_t end;
        pthread_t t;
        sem_init(&end, 0, 0);
        sigprocmask(SIG_BLOCK, &block, &old);
        if (threads == 2) pthread_create(&t, 0, idle_thread, &end);
        got = in_order = ordinary = 0;
        for (int i = 0; i < 200; i++) sigqueue(getpid(), SIGRTMIN, (union sigval){.sival_int = i});
        for (int i = 0; i < 3; i++) kill(getpid(), SIGUSR1);
        sigprocmask(SIG_SETMASK, &old, 0);
        if (got != 200 || in_order != 200 || ordinary != 1) printf("  %d came, %d in order, SIGUSR1 %d times\n", got, in_order, ordinary);
        check(got == 200 && in_order == 200 && ordinary == 1, threads == 1 ? "200 realtime signals in order, one thread" : "and two");
        sem_post(&end);
        if (threads == 2) pthread_join(t, 0);
    }
}

// SEM_UNDO: an operation done with the flag is owed back when the process
// ends, killed or not; exec keeps the debt, and fork does not inherit it
// (semop(2)). Each child says over a pipe when its operation is done, so the
// parent looks at the value at a known moment and not by luck of timing.
// The program execs itself again by this name, as the other stage-3 programs
// do (cposix does the same for its own tests).
#define SELF "/Applications/cabi.app"
static void *adds_two(void *id) {
    struct sembuf add = {1, 2, SEM_UNDO};
    semop(*(int *)id, &add, 1);
    return 0;
}

static void sem_undo(void) {
    int id = semget(IPC_PRIVATE, 2, 0600);
    check(id >= 0, "a set for SEM_UNDO");
    if (id < 0) return;
    struct sembuf up = {.sem_num = 0, .sem_op = 3, .sem_flg = SEM_UNDO};
    check(semop(id, &up, 1) == 0 && semctl(id, 0, GETVAL, 0) == 3, "an operation with SEM_UNDO changes the value");
    int fds[2];
    check(pipe(fds) == 0, "a pipe for the children to speak through");
    if (fds[0] < 0) return;
    char ok = 0;

    // fork does not inherit: the child ends with no debt of its own, and the
    // value the parent changed stands.
    pid_t child = fork();
    if (child == 0) _exit(0);
    check(child > 0, "a child that ends at once");
    check(waitpid(child, 0, 0) == child && semctl(id, 0, GETVAL, 0) == 3, "fork does not inherit the debt");

    // The debt is given back when the task ends, of its own accord: the child
    // raises a value, says so, waits a moment, and ends; only its ending may
    // give the change back, and the parent has seen the value by then.
    child = fork();
    if (child == 0) {
        struct sembuf add = {.sem_num = 1, .sem_op = 5, .sem_flg = SEM_UNDO};
        ok = semop(id, &add, 1) == 0;
        write(fds[1], &ok, 1);
        usleep(500000);
        _exit(0);
    }
    check(read(fds[0], &ok, 1) == 1 && ok, "the child raised the value");
    check(semctl(id, 1, GETVAL, 0) == 5, "and the set shows it");
    check(waitpid(child, 0, 0) == child, "and the child ended of its own accord");
    check(semctl(id, 1, GETVAL, 0) == 0, "and its ending gave the change back");

    // ...and when it is killed.
    child = fork();
    if (child == 0) {
        struct sembuf add = {.sem_num = 1, .sem_op = 7, .sem_flg = SEM_UNDO};
        ok = semop(id, &add, 1) == 0;
        write(fds[1], &ok, 1);
        for (;;) pause();
    }
    check(read(fds[0], &ok, 1) == 1 && ok, "a child that will be killed raised the value");
    check(semctl(id, 1, GETVAL, 0) == 7, "and the set shows it");
    kill(child, SIGKILL);
    check(waitpid(child, 0, 0) == child, "and it was killed");
    check(semctl(id, 1, GETVAL, 0) == 0, "and the killing gave the change back");

    // exec keeps the debt: the child raises a value, execs this program again
    // with the argument that ends it after a short wait, and the change comes
    // back when that program ends.
    child = fork();
    if (child == 0) {
        struct sembuf add = {.sem_num = 0, .sem_op = 2, .sem_flg = SEM_UNDO};
        ok = semop(id, &add, 1) == 0;
        write(fds[1], &ok, 1);
        char *args[] = {(char *)SELF, "end-at-once", (char *)0};
        execv(SELF, args);
        _exit(1);
    }
    check(read(fds[0], &ok, 1) == 1 && ok, "the child raised the value before it execed");
    check(semctl(id, 0, GETVAL, 0) == 5, "and the set shows it");
    check(waitpid(child, 0, 0) == child, "and the execed program ended");
    check(semctl(id, 0, GETVAL, 0) == 3, "exec kept the debt, and the ending gave it back");

    // What it is for: a lock whose owner is killed opens for the one that waits.
    union { int val; struct semid_ds *buf; } one = {.val = 1};
    semctl(id, 1, SETVAL, one);
    child = fork();
    if (child == 0) {
        struct sembuf take = {.sem_num = 1, .sem_op = -1, .sem_flg = SEM_UNDO};
        ok = semop(id, &take, 1) == 0;
        write(fds[1], &ok, 1);
        for (;;) pause();
    }
    read(fds[0], &ok, 1);
    pid_t waiter = fork();
    if (waiter == 0) {
        struct sembuf take = {.sem_num = 1, .sem_op = -1, .sem_flg = SEM_UNDO};
        struct timespec limit = {5, 0};
        _exit(semtimedop(id, &take, 1, &limit) == 0 ? 0 : 1);
    }
    for (int i = 0; i < 200 && semctl(id, 1, GETNCNT, 0) < 1; i++) usleep(10000);
    check(semctl(id, 1, GETNCNT, 0) == 1, "one waits for the lock another has");
    int status = 1;
    kill(child, SIGKILL);
    waitpid(child, 0, 0);
    check(waitpid(waiter, &status, 0) == waiter && status == 0, "the owner is killed, and the waiter gets the lock");
    check(semctl(id, 1, GETVAL, 0) == 1, "and leaves it open when it ends");

    // Two operations on one semaphore in one call; a value set outright, which
    // ends what was owed before; a thread that is gone before its process is.
    child = fork();
    if (child == 0) {
        struct sembuf two[] = {{1, 2, SEM_UNDO}, {1, 3, SEM_UNDO}};
        ok = semop(id, two, 2) == 0 && semctl(id, 1, GETVAL, 0) == 6;
        _exit(!ok);
    }
    check(waitpid(child, &status, 0) == child && status == 0 && semctl(id, 1, GETVAL, 0) == 1, "two operations on one semaphore are both taken back, once");
    child = fork();
    if (child == 0) {
        struct sembuf add = {1, 4, SEM_UNDO};
        one.val = 9;
        ok = semop(id, &add, 1) == 0 && semctl(id, 1, SETVAL, one) == 0;
        _exit(!ok);
    }
    check(waitpid(child, &status, 0) == child && status == 0 && semctl(id, 1, GETVAL, 0) == 9, "SETVAL ends what was owed");
    child = fork();
    if (child == 0) {
        pthread_t t;
        pthread_create(&t, 0, adds_two, &id);
        pthread_join(t, 0);
        usleep(20000);
        _exit(semctl(id, 1, GETVAL, 0) != 11);
    }
    check(waitpid(child, &status, 0) == child && status == 0, "what a thread added stays when the thread ends");
    check(semctl(id, 1, GETVAL, 0) == 9, "and goes when its process does");
    close(fds[0]);
    close(fds[1]);
    semctl(id, 0, IPC_RMID, 0);
}

// Port 0 asks for a free port when the socket is bound, not when it listens.
static void any_port(void) {
    struct sockaddr_in a[2];
    int s[2];
    for (int i = 0; i < 2; i++) {
        socklen_t n = sizeof a[i];
        memset(&a[i], 0, n);
        a[i].sin_family = AF_INET;
        a[i].sin_addr.s_addr = htonl(INADDR_LOOPBACK);
        s[i] = socket(AF_INET, SOCK_STREAM, 0);
        bind(s[i], (void *)&a[i], n);
        getsockname(s[i], (void *)&a[i], &n);
    }
    check(a[0].sin_port && a[1].sin_port && a[0].sin_port != a[1].sin_port, "two sockets bound to port 0 know their ports");
    struct timeval limit = {5, 0};
    setsockopt(s[0], SOL_SOCKET, SO_RCVTIMEO, &limit, sizeof limit);
    int c = socket(AF_INET, SOCK_STREAM | SOCK_NONBLOCK, 0);
    check(listen(s[0], 1) == 0 && (connect(c, (void *)&a[0], sizeof a[0]) == 0 || errno == EINPROGRESS), "one listens there");
    int t = accept(s[0], 0, 0);
    check(t >= 0, "and takes a connection from its own thread");
    close(t);
    close(c);
    close(s[0]);
    close(s[1]);
}

// bind(2) must refuse a port another socket already holds, and not leave it
// for listen(2) to find: the same address twice; the wildcard against a named
// one; a socket that bound and never listens; a port whose old connection is
// in TIME_WAIT, with and without SO_REUSEADDR; and UDP the same way.
static int bind4(int type, int port, uint32_t addr, int reuse) {
    int s = socket(AF_INET, type, 0);
    int one = 1;
    if (s < 0) return -1;
    if (reuse && setsockopt(s, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one) != 0) {
        close(s);
        return -1;
    }
    struct sockaddr_in a = {0};
    a.sin_family = AF_INET;
    a.sin_port = htons(port);
    a.sin_addr.s_addr = addr;
    if (bind(s, (struct sockaddr *)&a, sizeof a) != 0) {
        close(s);
        return -1;
    }
    return s;
}

static int bound_port(int type) {
    int s = bind4(type, 0, htonl(INADDR_LOOPBACK), 0);
    if (s < 0) return 0;
    struct sockaddr_in a = {0};
    socklen_t n = sizeof a;
    getsockname(s, (struct sockaddr *)&a, &n);
    close(s);
    return ntohs(a.sin_port);
}

static void bind_conflicts(void) {
    int p = bound_port(SOCK_STREAM);
    check(p != 0, "a free port of its own to try");
    int a = bind4(SOCK_STREAM, p, htonl(INADDR_LOOPBACK), 0);
    check(a >= 0, "the first bind of a free port");
    int b = bind4(SOCK_STREAM, p, htonl(INADDR_LOOPBACK), 0);
    check(b < 0 && errno == EADDRINUSE, "the same address twice is refused at bind");
    if (b >= 0) close(b);
    int c = bind4(SOCK_STREAM, p, htonl(INADDR_ANY), 0);
    check(c < 0 && errno == EADDRINUSE, "0.0.0.0 against a named address is refused");
    if (c >= 0) close(c);
    int d = bind4(SOCK_STREAM, p, htonl(0x7f000002), 0);
    check(d >= 0, "a different address on the same port is not a conflict");
    int e = bind4(SOCK_STREAM, p, htonl(INADDR_LOOPBACK), 1);
    check(e < 0 && errno == EADDRINUSE, "SO_REUSEADDR does not excuse a socket that is alive");
    if (e >= 0) close(e);
    check(close(a) == 0 && close(d) == 0, "they close");
    int f = bind4(SOCK_STREAM, p, htonl(INADDR_LOOPBACK), 0);
    check(f >= 0, "and after the close the port is free again");
    if (f >= 0) close(f);

    // A connection the client closes first leaves its port in TIME_WAIT for a
    // couple of seconds: bind must refuse it, unless SO_REUSEADDR says the
    // caller knows what it is doing.
    int l = bind4(SOCK_STREAM, 0, htonl(INADDR_LOOPBACK), 0);
    check(l >= 0 && listen(l, 1) == 0, "a listener for the TIME_WAIT case");
    struct sockaddr_in la = {0};
    socklen_t ln = sizeof la;
    getsockname(l, (struct sockaddr *)&la, &ln);
    int cli = socket(AF_INET, SOCK_STREAM | SOCK_NONBLOCK, 0);
    struct sockaddr_in ca = {0};
    ca.sin_family = AF_INET;
    ca.sin_port = la.sin_port;
    ca.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    int joined = connect(cli, (struct sockaddr *)&ca, sizeof ca) == 0;
    int srv = accept(l, 0, 0);
    check(joined || errno == EINPROGRESS, "a connection to make TIME_WAIT of");
    check(srv >= 0, "and one that takes it");
    struct sockaddr_in me = {0};
    socklen_t mn = sizeof me;
    getsockname(cli, (struct sockaddr *)&me, &mn);
    int cp = ntohs(me.sin_port);
    close(cli);
    if (srv >= 0) close(srv);
    if (l >= 0) close(l);
    int t = bind4(SOCK_STREAM, cp, htonl(INADDR_LOOPBACK), 0);
    check(t < 0 && errno == EADDRINUSE, "a port in TIME_WAIT is refused without SO_REUSEADDR");
    if (t >= 0) close(t);
    // Each round asks both: the plain bind must keep failing while the one
    // with SO_REUSEADDR takes the port, which is what shows the port is held
    // by a TIME_WAIT connection and not simply free again.
    int over = -1, gone = 0;
    for (int i = 0; i < 12 && over < 0; i++) {
        int plain = bind4(SOCK_STREAM, cp, htonl(INADDR_LOOPBACK), 0);
        if (plain >= 0) {
            gone = 1;
            close(plain);
            break;
        }
        over = bind4(SOCK_STREAM, cp, htonl(INADDR_LOOPBACK), 1);
        if (over < 0) usleep(100000);
    }
    check(over >= 0 && !gone, "and taken with SO_REUSEADDR while the plain bind still fails");
    if (over >= 0) close(over);

    int q = bound_port(SOCK_DGRAM);
    check(q != 0, "a free UDP port to try");
    int u1 = bind4(SOCK_DGRAM, q, htonl(INADDR_LOOPBACK), 0);
    check(u1 >= 0, "the first UDP bind of a free port");
    int u2 = bind4(SOCK_DGRAM, q, htonl(INADDR_LOOPBACK), 0);
    check(u2 < 0 && errno == EADDRINUSE, "UDP the same address twice is refused");
    if (u2 >= 0) close(u2);
    int u3 = bind4(SOCK_DGRAM, q, htonl(INADDR_ANY), 0);
    check(u3 < 0 && errno == EADDRINUSE, "UDP 0.0.0.0 against a named address is refused");
    if (u3 >= 0) close(u3);
    int u4 = bind4(SOCK_DGRAM, q, htonl(INADDR_LOOPBACK), 1);
    check(u4 < 0 && errno == EADDRINUSE, "nor does it share with one that asks and one that does not");
    if (u4 >= 0) close(u4);
    check(close(u1) == 0, "the UDP socket closes");
    int u5 = bind4(SOCK_DGRAM, q, htonl(INADDR_LOOPBACK), 0);
    check(u5 >= 0, "and after the close the UDP port is free again");
    if (u5 >= 0) close(u5);

    // Two that both ask share it. One packet goes to one of them, and closing
    // that one leaves the other in place.
    int s1 = bind4(SOCK_DGRAM, q, htonl(INADDR_LOOPBACK), 1), s2 = bind4(SOCK_DGRAM, q, htonl(INADDR_LOOPBACK), 1);
    check(s1 >= 0 && s2 >= 0, "UDP sockets that both ask for SO_REUSEADDR share a port");
    int from = socket(AF_INET, SOCK_DGRAM, 0);
    struct sockaddr_in to = {.sin_family = AF_INET, .sin_port = htons(q), .sin_addr.s_addr = htonl(INADDR_LOOPBACK)};
    char b1[4], b2[4];
    sendto(from, "one", 3, 0, (struct sockaddr *)&to, sizeof to);
    int r1 = recv(s1, b1, sizeof b1, MSG_DONTWAIT), r2 = recv(s2, b2, sizeof b2, MSG_DONTWAIT);
    check((r1 == 3) + (r2 == 3) == 1, "one packet goes to one of them");
    close(s2);
    sendto(from, "two", 3, 0, (struct sockaddr *)&to, sizeof to);
    check(recv(s1, b1, sizeof b1, MSG_DONTWAIT) == 3 && !memcmp(b1, "two", 3), "and to the other when that one is closed");
    close(s1);
    close(from);
}

// The two families have a port each when the IPv6 socket asks for it; a server
// that starts again takes its port back although clients are still connected;
// a socket that is bound connects from there.
static void bind_servers(void) {
    int p = bound_port(SOCK_STREAM), yes = 1;
    int v4 = bind4(SOCK_STREAM, p, htonl(INADDR_ANY), 0);
    int v6 = socket(AF_INET6, SOCK_STREAM, 0);
    struct sockaddr_in6 any = {.sin6_family = AF_INET6, .sin6_port = htons(p)};
    check(v4 >= 0 && listen(v4, 4) == 0, "a server on 0.0.0.0");
    check(bind(v6, (struct sockaddr *)&any, sizeof any) != 0 && errno == EADDRINUSE, "[::] covers IPv4 too, so it is refused");
    setsockopt(v6, IPPROTO_IPV6, IPV6_V6ONLY, &yes, sizeof yes);
    check(bind(v6, (struct sockaddr *)&any, sizeof any) == 0 && listen(v6, 4) == 0, "[::] with IPV6_V6ONLY stands beside it");
    close(v6);

    struct sockaddr_in to = {.sin_family = AF_INET, .sin_port = htons(p), .sin_addr.s_addr = htonl(INADDR_LOOPBACK)};
    struct sockaddr_in me = {0};
    socklen_t n = sizeof me;
    int q = bound_port(SOCK_STREAM);
    int client = bind4(SOCK_STREAM, q, htonl(INADDR_LOOPBACK), 0);
    check(client >= 0 && connect(client, (struct sockaddr *)&to, sizeof to) == 0, "a bound socket connects");
    int served = accept(v4, (struct sockaddr *)&me, &n);
    check(served >= 0 && ntohs(me.sin_port) == q, "and the server sees the port it was bound to");
    close(v4);
    int again = bind4(SOCK_STREAM, p, htonl(INADDR_ANY), 0);
    check(again < 0 && errno == EADDRINUSE, "a server that starts again is refused while a client is connected");
    if (again >= 0) close(again);
    again = bind4(SOCK_STREAM, p, htonl(INADDR_ANY), 1);
    check(again >= 0 && listen(again, 4) == 0, "and not with SO_REUSEADDR");
    if (again >= 0) close(again);
    if (served >= 0) close(served);
    close(client);
}

// The files of /proc are texts made when they are opened. A position past the
// end has nothing to read, and reading at a position leaves the file's own.
static void proc_positions(void) {
    char a[64], b[64];
    int fd = open("/proc/meminfo", O_RDONLY);
    check(fd >= 0 && read(fd, a, sizeof a) == sizeof a, "a file of /proc");
    check(lseek(fd, 1 << 20, SEEK_SET) == 1 << 20 && read(fd, b, sizeof b) == 0, "nothing past its end");
    check(lseek(fd, -10, SEEK_END) > 0 && read(fd, b, sizeof b) == 10 && read(fd, b, sizeof b) == 0, "its last ten bytes, then the end");
    check(lseek(fd, 5, SEEK_SET) == 5 && pread(fd, b, sizeof b, 0) == sizeof b && !memcmp(b, a, 8), "pread from the start");
    check(pread(fd, b, sizeof b, 1 << 20) == 0 && pread(fd, b, sizeof b, 0x7fffffffffffffffL) == 0, "pread past the end");
    check(read(fd, b, 3) == 3 && !memcmp(b, a + 5, 3), "and the position is where it was");
    close(fd);
    int ends[2];
    check(pipe(ends) == 0 && refused(pread(ends[0], b, 1, 0), ESPIPE) && refused(pwrite(ends[1], b, 1, 0), ESPIPE), "a pipe has no positions");
    close(ends[0]);
    close(ends[1]);
}

static void small_calls(void) {
    struct epoll_event e;
    int p = epoll_create1(0);
    check(refused(syscall(SYS_epoll_pwait, p, &e, 0, 0, 0, 8), EINVAL), "epoll with room for no event");
    check(refused(syscall(SYS_epoll_pwait, p, &e, -1, 0, 0, 8), EINVAL), "epoll with room for -1 events");
    close(p);
    long open_how[3] = {O_RDONLY, 0, 0};
    check(refused(syscall(SYS_openat2, AT_FDCWD, "/tmp", open_how, sizeof open_how), ENOSYS), "openat2 is not there, and says so");
    check(syscall(SYS_getpgid, 0) == getpgrp(), "getpgid(0)");
    unsigned char one[300] = {0}, two[300] = {0};
    int zeros = 0;
    for (int n = 16; n <= 300; n += 142) {
        zeros += syscall(SYS_getrandom, one, n, 0) != n || syscall(SYS_getrandom, two, n, 0) != n || memcmp(one, two, n) == 0;
        memset(one, 0, sizeof one);
        zeros += syscall(SYS_getrandom, one, n - 1, 0) != n - 1 || one[n - 1] != 0;
    }
    check(zeros == 0, "getrandom fills what it says and no more");
    check(refused(syscall(SYS_getrandom, 8, 16, 0), EFAULT) && refused(syscall(SYS_getrandom, one, 16, 64), EINVAL), "and refuses a bad place and bad flags");
    check(refused(prctl(0x53564d41, 0, one, 4096, "name"), EINVAL), "memory has no names");
    struct timespec a, b;
    clock_gettime(CLOCK_MONOTONIC, &a);
    for (int i = 0; i < 5000; i++) syscall(SYS_getrandom, one, 8, 0);
    clock_gettime(CLOCK_MONOTONIC, &b);
    printf("getrandom: %.2f us a call\n", ((b.tv_sec - a.tv_sec) * 1e6 + (b.tv_nsec - a.tv_nsec) / 1e3) / 5000);
}

struct note { long kind; char text[64]; };

static int put(int q, long kind, const char *text, int flags) {
    struct note n = {.kind = kind};
    strcpy(n.text, text);
    return msgsnd(q, &n, strlen(text) + 1, flags);
}

static int take(int q, long kind, int flags, const char *want) {
    struct note n = {0};
    ssize_t got = msgrcv(q, &n, sizeof n.text, kind, flags);
    return got == (ssize_t)strlen(want) + 1 && strcmp(n.text, want) == 0;
}

static void *remove_soon(void *p) {
    usleep(30000);
    msgctl(*(int *)p, IPC_RMID, 0);
    return 0;
}

static void *interrupt_soon(void *p) {
    usleep(30000);
    pthread_kill(*(pthread_t *)p, SIGUSR2);
    return 0;
}


static void many_messages(void) {
    int s[2];
    check(socketpair(AF_UNIX, SOCK_DGRAM, 0, s) == 0, "a pair of sockets");
    char in[5][8], *out[3] = {"one", "three", "seven.."};
    struct iovec from[3], to[5];
    struct mmsghdr a[3] = {0}, b[5] = {0};
    for (int i = 0; i < 3; i++) {
        from[i] = (struct iovec){out[i], strlen(out[i])};
        a[i].msg_hdr.msg_iov = &from[i], a[i].msg_hdr.msg_iovlen = 1;
    }
    for (int i = 0; i < 5; i++) {
        to[i] = (struct iovec){in[i], 8};
        b[i].msg_hdr.msg_iov = &to[i], b[i].msg_hdr.msg_iovlen = 1;
    }
    check(sendmmsg(s[0], a, 3, 0) == 3 && a[2].msg_len == 7, "three messages with one call");
    struct timespec none = {0, 0}, soon = {0, 50000000}, bad = {0, 1000000000}, t, u;
    check(recvmmsg(s[1], b, 2, 0, &none) >= 1 && b[0].msg_len == 3 && !memcmp(in[0], "one", 3), "a limit of zero takes what is there");
    while (recvmmsg(s[1], b, 5, MSG_DONTWAIT, 0) > 0) {}
    check(errno == EAGAIN, "nothing left");
    check(sendmmsg(s[0], a, 3, 0) == 3 && recvmmsg(s[1], b, 5, MSG_WAITFORONE, 0) == 3 && b[1].msg_len == 5 && !memcmp(in[1], "three", 5) && b[2].msg_len == 7, "all that came, each with its length");
    clock_gettime(CLOCK_MONOTONIC, &t);
    int r = recvmmsg(s[1], b, 5, 0, &soon), e = errno;
    clock_gettime(CLOCK_MONOTONIC, &u);
    long ms = (u.tv_sec - t.tv_sec) * 1000 + (u.tv_nsec - t.tv_nsec) / 1000000;
    check(r == -1 && e == EAGAIN && ms >= 49 && ms < 1000, "the limit ends the wait");
    check(refused(recvmmsg(s[1], b, 5, 0, &bad), EINVAL), "a limit that is no time");
    fflush(stdout);
    int pid = fork();
    if (pid == 0) {
        usleep(30000);
        _exit(sendmmsg(s[0], a, 1, 0) != 1);
    }
    check(recvmmsg(s[1], b, 5, MSG_WAITFORONE, 0) == 1 && b[0].msg_len == 3, "it waits for the first one only");
    waitpid(pid, 0, 0);
    close(s[0]), close(s[1]);
}

static void message_queues(void) {
    key_t name = ftok("/tmp", 'q');
    int old = msgget(name, 0);
    if (old >= 0) msgctl(old, IPC_RMID, 0);
    check(refused(msgget(name, 0), ENOENT), "no queue yet");
    int q = msgget(name, IPC_CREAT | IPC_EXCL | 0620);
    check(q >= 0 && msgget(name, 0) == q, "a message queue");
    check(refused(msgget(name, IPC_CREAT | IPC_EXCL | 0620), EEXIST), "its name is taken once");
    check(put(q, 3, "three", 0) == 0 && put(q, 1, "one", 0) == 0 && put(q, 2, "two", 0) == 0 && put(q, 1, "one more", 0) == 0, "four messages");
    struct msqid_ds d = {0};
    check(msgctl(q, IPC_STAT, &d) == 0 && d.msg_qnum == 4 && d.__msg_cbytes == 23 && d.msg_lspid == getpid() && d.msg_lrpid == 0 && d.msg_rtime == 0
              && labs(d.msg_stime - time(0)) < 5 && (d.msg_perm.mode & 0777) == 0620 && d.msg_perm.uid == geteuid(), "every field is where the header says");
    struct note n;
    check(refused(msgrcv(q, &n, 2, 0, 0), E2BIG), "too long for the buffer, and it stays");
    check(take(q, 2, 0, "two") && take(q, -2, 0, "one") && take(q, 1, MSG_EXCEPT, "three") && take(q, 0, 0, "one more"), "by type, by the lowest type, by any but one, the first");
    check(refused(msgrcv(q, &n, 64, 0, IPC_NOWAIT), ENOMSG), "an empty queue");
    check(refused(put(q, 0, "x", 0), EINVAL), "a type is above zero");
    check(put(q, 1, "long", 0) == 0 && msgrcv(q, &n, 2, 0, MSG_NOERROR) == 2 && n.text[1] == 'o', "MSG_NOERROR cuts it");

    int other = msgget(IPC_PRIVATE, 0600), st = -1, rounds = 2000;
    fflush(stdout);
    struct timespec a, b;
    clock_gettime(CLOCK_MONOTONIC, &a);
    int pid = fork();
    if (pid == 0) {
        for (int i = 0; i < rounds; i++)
            if (!take(q, 0, 0, "ping") || put(other, 1, "pong", 0)) _exit(1);
        _exit(0);
    }
    int good = 1;
    for (int i = 0; i < rounds && good; i++) good = put(q, 1, "ping", 0) == 0 && take(other, 0, 0, "pong");
    waitpid(pid, &st, 0);
    clock_gettime(CLOCK_MONOTONIC, &b);
    check(good && st == 0, "two processes talk through two queues");
    printf("a message there and back: %.1f us\n", ((b.tv_sec - a.tv_sec) * 1e6 + (b.tv_nsec - a.tv_nsec) / 1e3) / rounds);

    int sent = 0;
    while (put(other, 1, "fill the queue until nothing more goes into it", IPC_NOWAIT) == 0) sent++;
    check(errno == EAGAIN && sent == 16384 / 47, "a full queue");
    fflush(stdout);
    pid = fork();
    if (pid == 0) {
        usleep(30000);
        _exit(take(other, 0, 0, "fill the queue until nothing more goes into it") ? 0 : 1);
    }
    check(put(other, 1, "room again", 0) == 0, "a sender waits for room");
    waitpid(pid, &st, 0);
    msgctl(other, IPC_RMID, 0);

    struct sigaction act = {.sa_handler = nothing, .sa_flags = SA_RESTART};
    sigaction(SIGUSR2, &act, 0);
    pthread_t self = pthread_self(), t;
    pthread_create(&t, 0, interrupt_soon, &self);
    check(refused(msgrcv(q, &n, 64, 0, 0), EINTR), "a signal ends the wait, SA_RESTART or not");
    pthread_join(t, 0);
    pthread_create(&t, 0, remove_soon, &q);
    check(refused(msgrcv(q, &n, 64, 0, 0), EIDRM), "so does the end of the queue");
    pthread_join(t, 0);
    check(refused(put(q, 1, "x", 0), EINVAL), "which is gone");
}

// A robust mutex whose owner ends goes to the next thread or process that wants
// it, with the news that the owner died.
static void *take_and_end(void *p) {
    pthread_mutex_lock(p);
    return 0;
}

static void *take_and_wait(void *p) {
    pthread_mutex_lock(p);
    usleep(50000);
    return 0;
}

static void robust(void) {
    void *head = (void *)1;
    size_t size = 0;
    check(syscall(SYS_get_robust_list, 0, &head, &size) == 0 && size == 24 && head != (void *)1, "get_robust_list");
    check(refused(syscall(SYS_set_robust_list, 0, 23), EINVAL), "set_robust_list knows its size");
    pthread_mutex_t *m = mmap(0, 4096, RW, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    pthread_mutexattr_t a;
    pthread_mutexattr_init(&a);
    check(pthread_mutexattr_setrobust(&a, PTHREAD_MUTEX_ROBUST) == 0, "robust mutexes exist");
    pthread_mutexattr_setpshared(&a, PTHREAD_PROCESS_SHARED);
    pthread_t t;
    for (int wait = 0; wait < 2; wait++) {
        pthread_mutex_init(m, &a);
        pthread_create(&t, 0, wait ? take_and_wait : take_and_end, m);
        if (wait) usleep(20000);
        else pthread_join(t, 0);
        int r = pthread_mutex_lock(m);
        check(r == EOWNERDEAD, wait ? "a waiting thread gets the lock of one that ends" : "the lock of a thread that ended");
        if (wait) pthread_join(t, 0);
        check(pthread_mutex_consistent(m) == 0 && pthread_mutex_unlock(m) == 0 && pthread_mutex_lock(m) == 0, "and repairs it");
        pthread_mutex_unlock(m);
    }
    for (int how = 0; how < 2; how++) {
        fflush(stdout);
        int pid = fork(), st = 0;
        if (pid == 0) {
            pthread_mutex_lock(m);
            usleep(30000);
            if (how) raise(SIGKILL);
            _exit(0);
        }
        usleep(15000);
        int r = pthread_mutex_lock(m);
        check(r == EOWNERDEAD, how ? "the lock of a process that was killed" : "the lock of a process that ended");
        pthread_mutex_consistent(m);
        pthread_mutex_unlock(m);
        waitpid(pid, &st, 0);
    }
    munmap(m, 4096);
}

// What setrlimit(2) sets is kept, enforced and handed on.
static int limited(int which, rlim_t most) {
    struct rlimit l = {most, most}, now;
    return setrlimit(which, &l) == 0 && getrlimit(which, &now) == 0 && now.rlim_cur == most && now.rlim_max == most;
}

static void *room(size_t n, int prot) {
    return mmap(0, n, prot, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
}

static int in_child(int (*f)(void)) {
    fflush(stdout);
    int pid = fork(), st = -1;
    if (pid == 0) _exit(f());
    waitpid(pid, &st, 0);
    return WIFEXITED(st) ? WEXITSTATUS(st) : -1;
}

static int no_room(void) {
    errno = 0;
    return room(64 * MB, RW) == MAP_FAILED && errno == ENOMEM ? 0 : 1;
}

static int data_limit(void) {
    if (!limited(RLIMIT_DATA, 32 * MB)) return 1;
    void *small = room(8 * MB, RW), *none = room(64 * MB, PROT_NONE);
    if (small == MAP_FAILED || none == MAP_FAILED) return 2;
    if (no_room()) return 3;
    if (mprotect(none, 64 * MB, RW) != -1 || errno != ENOMEM) return 4;
    long end = syscall(SYS_brk, 0);
    if (syscall(SYS_brk, end + 64 * MB) != end) return 5;
    if (mremap(small, 8 * MB, 64 * MB, MREMAP_MAYMOVE) != MAP_FAILED || errno != ENOMEM) return 6;
    if (mmap(small, 8 * MB, RW, MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED, -1, 0) != small) return 7;
    if (in_child(no_room)) return 8;
    for (int i = 0; i < 100; i++) {
        void *p = room(16 * MB, RW);
        if (p == MAP_FAILED || munmap(p, 16 * MB)) return 9;
    }
    return 0;
}

static int space_limit(void) {
    if (!limited(RLIMIT_AS, 48 * MB)) return 1;
    if (room(64 * MB, PROT_NONE) != MAP_FAILED || errno != ENOMEM) return 2;
    return room(4 * MB, PROT_NONE) == MAP_FAILED ? 3 : 0;
}

static int process_limit(void) {
    if (setgid(1234) || setuid(1234)) return 1;
    if (!limited(RLIMIT_NPROC, 1)) return 2;
    char line[4096] = "";
    int f = open("/proc/self/status", O_RDONLY);
    if (read(f, line, sizeof line - 1) <= 0 || !strstr(line, "Uid:\t1234")) return 6;
    close(f);
    if (fork() != -1 || errno != EAGAIN) return 3;
    pthread_t t;
    if (pthread_create(&t, 0, idle_thread, 0) != EAGAIN) return 4;
    struct rlimit more = {1, 2};
    return setrlimit(RLIMIT_NPROC, &more) == -1 && errno == EPERM ? 0 : 5;
}

static void limits(void) {
    int r = in_child(data_limit);
    if (r) printf("data_limit stopped at %d\n", r);
    check(r == 0, "RLIMIT_DATA holds for mmap, mprotect, brk and mremap, and over fork");
    r = in_child(space_limit);
    if (r) printf("space_limit stopped at %d\n", r);
    check(r == 0, "RLIMIT_AS holds");
    r = in_child(process_limit);
    if (r) printf("process_limit stopped at %d\n", r);
    check(r == 0, "RLIMIT_NPROC holds for fork and threads, and cannot be raised");
    struct rlimit l;
    check(refused(prlimit(99999999, RLIMIT_DATA, 0, &l), ESRCH), "prlimit of no process");
    check(getrlimit(RLIMIT_DATA, &l) == 0 && l.rlim_cur == RLIM_INFINITY, "a child's limits are its own");
    struct statvfs v;
    check(statvfs("/", &v) == 0 && v.f_files > 0 && v.f_files >= v.f_ffree, "statvfs counts the files");
    struct timespec omit[2] = {{0, UTIME_OMIT}, {0, UTIME_OMIT}};
    check(refused(utimensat(AT_FDCWD, "/dev/null/no", omit, 0), ENOTDIR), "a path through a device is ENOTDIR");
}

// The notes of a core file: every number comes from elf.h.
static void core_notes(void) {
    struct rlimit big = {RLIM_INFINITY, RLIM_INFINITY};
    fflush(stdout);
    int pid = fork(), st = 0;
    if (pid == 0) {
        setrlimit(RLIMIT_CORE, &big);
        signal(SIGABRT, SIG_DFL);
        abort();
    }
    waitpid(pid, &st, 0);
    check(WIFSIGNALED(st) && WTERMSIG(st) == SIGABRT && WCOREDUMP(st), "a program that aborts leaves a core file");
    char name[64];
    snprintf(name, sizeof name, "/cores/core.%d", pid);
    int f = open(name, O_RDONLY);
    static char b[65536];
    ssize_t n = f < 0 ? -1 : read(f, b, sizeof b);
    check(n > (ssize_t)sizeof(Elf64_Ehdr), "it can be read");
    if (n <= (ssize_t)sizeof(Elf64_Ehdr)) return;
    Elf64_Ehdr *h = (void *)b;
    Elf64_Phdr *ph = (void *)(b + h->e_phoff);
    int status = 0, fp = 0, aux = 0;
    for (int i = 0; i < h->e_phnum; i++) {
        if (ph[i].p_type != PT_NOTE) continue;
        for (size_t at = ph[i].p_offset; at + 12 <= ph[i].p_offset + ph[i].p_filesz && at + 12 <= (size_t)n;) {
            Elf64_Nhdr *t = (void *)(b + at);
            if (t->n_type == NT_PRSTATUS) status = t->n_descsz;
            if (t->n_type == NT_PRFPREG) fp = t->n_descsz;
            if (t->n_type == NT_AUXV) aux = t->n_descsz;
            at += 12 + ((t->n_namesz + 3) & ~3u) + ((t->n_descsz + 3) & ~3u);
        }
    }
#ifdef __x86_64__
    check(status == 336 && fp == 512, "the registers and the floating-point registers are in it");
#else
    check(status == 392 && fp == 528, "the registers and the floating-point registers are in it");
#endif
    check(aux > 0, "and the auxiliary vector");
    close(f);
    unlink(name);
}

#ifdef __x86_64__
// The calls only this processor has. `junk` fills the registers a call does not
// use: the upper half of an int, the argument of a call without one.
#define JUNK 0xdead0000deadul

static long raw(long nr, uint64_t a, uint64_t b, uint64_t c, uint64_t d, uint64_t e) {
    long r;
    register uint64_t r10 __asm__("r10") = d, r8 __asm__("r8") = e;
    __asm__ volatile("syscall" : "=a"(r) : "a"(nr), "D"(a), "S"(b), "d"(c), "r"(r10), "r"(r8) : "rcx", "r11", "memory");
    return r;
}

static void old_calls(void) {
    check(raw(SYS_getpgrp, JUNK, JUNK, JUNK, JUNK, JUNK) == getpgid(0), "getpgrp looks at no register");

    time_t now = time(0), t = 0;
    long r = raw(SYS_time, (uint64_t)&t, 0, 0, 0, 0);
    check(r == t && r >= now && r <= now + 2, "time(&t) answers the time as well");
    check(raw(SYS_time, 0, 0, 0, 0, 0) >= now, "time(0)");

    struct timezone z = {7, 7};
    check(raw(SYS_gettimeofday, 0, (uint64_t)&z, 0, 0, 0) == 0 && z.tz_minuteswest == 0, "gettimeofday of the zone only");
    struct timeval tv = {-1, -1};
    check(raw(SYS_gettimeofday, (uint64_t)&tv, 0, 0, 0, 0) == 0 && tv.tv_sec >= now && tv.tv_usec >= 0 && tv.tv_usec < 1000000, "gettimeofday");

    struct stat s;
    int64_t both[2] = {1500000000, 1600000000};
    r = raw(SYS_utime, (uint64_t)"/tmp/cabi-file", (uint64_t)both, 0, 0, 0);
    check(r == 0 && stat("/tmp/cabi-file", &s) == 0 && s.st_mtime == 1600000000, "utime sets the second time as the file's");
    struct timeval pair[2] = {{1500000000, 5}, {1400000000, 999999}};
    r = raw(SYS_utimes, (uint64_t)"/tmp/cabi-file", (uint64_t)pair, 0, 0, 0);
    check(r == 0 && stat("/tmp/cabi-file", &s) == 0 && s.st_mtime == 1400000000, "utimes");
    pair[1].tv_usec = 1000000;
    check(raw(SYS_utimes, (uint64_t)"/tmp/cabi-file", (uint64_t)pair, 0, 0, 0) == -EINVAL, "utimes refuses a million microseconds");

    int p[2];
    pipe(p);
    write(p[1], "x", 1);
    fd_set in;
    FD_ZERO(&in);
    FD_SET(p[0], &in);
    struct timeval wait = {0, 1500000};
    check(raw(SYS_select, p[0] + 1, (uint64_t)&in, 0, 0, (uint64_t)&wait) == 1, "select takes more than a second of microseconds");
    wait = (struct timeval){-1, 0};
    check(raw(SYS_select, 0, 0, 0, 0, (uint64_t)&wait) == -EINVAL, "select refuses a negative time");
    check(raw(SYS_select, 0, 0, 0, 0, 8) == -EFAULT, "select with a bad pointer");
    struct { int fd; short want, got; } one = {p[0], 1, 0};
    read(p[0], &(char){0}, 1);
    struct timespec a, b;
    clock_gettime(CLOCK_MONOTONIC, &a);
    r = raw(SYS_poll, (uint64_t)&one, 1, JUNK << 32 | 50, 0, 0);
    clock_gettime(CLOCK_MONOTONIC, &b);
    double took = b.tv_sec - a.tv_sec + (b.tv_nsec - a.tv_nsec) / 1e9;
    check(r == 0 && took > 0.04 && took < 5, "poll's time is an int");
    close(p[0]);
    close(p[1]);

    check(raw(SYS_alarm, 100, 0, 0, 0, 0) == 0, "alarm, the first");
    check(raw(SYS_alarm, 50, 0, 0, 0, 0) == 100, "the second answers what was left of the first");
    struct itimerval soon = {{0, 0}, {0, 400000}};
    setitimer(ITIMER_REAL, &soon, 0);
    check(raw(SYS_alarm, 0, 0, 0, 0, 0) == 1, "less than a second left is 1 and not 0");
    check(raw(SYS_alarm, 0, 0, 0, 0, 0) == 0, "none left is 0");
}
#endif

// Access times: utimensat sets the access and the modification time apart,
// stat shows both, UTIME_OMIT leaves one alone and UTIME_NOW takes the clock;
// a read leaves the access time alone, which is the point of the relatime
// rule kept by not stamping reads at all.
static void access_times(void) {
    const char *path = "/tmp/cabi-times";
    int fd = open(path, O_RDWR | O_CREAT, 0600);
    check(fd >= 0, "a file for the times");
    if (fd < 0) return;
    write(fd, "x", 1);
    close(fd);
    struct stat s;
    check(stat(path, &s) == 0, "stat finds it");

    struct timespec pair[2] = {{1200000000, 111}, {1300000000, 222}};
    check(utimensat(AT_FDCWD, path, pair, 0) == 0, "utimensat takes both times");
    // The times are kept to the second, as the modification time always was.
    check(stat(path, &s) == 0 && s.st_atim.tv_sec == 1200000000, "stat shows the access time it was given");
    check(s.st_mtim.tv_sec == 1300000000, "and the modification time too, apart from it");

    // UTIME_OMIT on the access time: only the modification time moves.
    pair[0].tv_nsec = UTIME_OMIT;
    pair[1].tv_sec = 1350000000;
    pair[1].tv_nsec = 0;
    check(utimensat(AT_FDCWD, path, pair, 0) == 0, "UTIME_OMIT on the access time");
    check(stat(path, &s) == 0 && s.st_atim.tv_sec == 1200000000 && s.st_mtim.tv_sec == 1350000000, "only the modification time moved");

    // UTIME_OMIT on the modification time: only the access time moves.
    pair[0].tv_nsec = 0;
    pair[0].tv_sec = 1150000000;
    pair[1].tv_nsec = UTIME_OMIT;
    check(utimensat(AT_FDCWD, path, pair, 0) == 0, "UTIME_OMIT on the modification time");
    check(stat(path, &s) == 0 && s.st_atim.tv_sec == 1150000000 && s.st_mtim.tv_sec == 1350000000, "only the access time moved");

    // UTIME_NOW takes the clock.
    pair[0].tv_nsec = UTIME_NOW;
    pair[1].tv_nsec = UTIME_NOW;
    time_t before = time(0);
    check(utimensat(AT_FDCWD, path, pair, 0) == 0, "UTIME_NOW on both");
    check(stat(path, &s) == 0 && s.st_atim.tv_sec >= before && s.st_mtim.tv_sec >= before, "both times are now");

    // A read leaves the access time alone.
    fd = open(path, O_RDONLY);
    check(fd >= 0, "open for the read");
    if (fd >= 0) {
        char buf[16];
        read(fd, buf, sizeof buf);
        close(fd);
        struct stat s2;
        check(stat(path, &s2) == 0 && s2.st_atim.tv_sec == s.st_atim.tv_sec, "a read leaves the access time alone");
    }

    // A nanosecond count out of range is refused.
    pair[0].tv_sec = 0;
    pair[0].tv_nsec = 1000000000;
    pair[1].tv_nsec = UTIME_OMIT;
    check(refused(utimensat(AT_FDCWD, path, pair, 0), EINVAL), "a nanosecond count of a billion is EINVAL");
    // A moment before 1970, which an old archive may hold, is kept as 1970.
    pair[0].tv_nsec = 0;
    pair[0].tv_sec = (time_t)-86400;
    check(utimensat(AT_FDCWD, path, pair, 0) == 0 && stat(path, &s) == 0 && s.st_atim.tv_sec == 0, "a time before 1970 becomes 1970");
    // The pair is 32 bytes: nothing behind it is read, not even the next page.
    long page = sysconf(_SC_PAGESIZE);
    char *two = mmap(0, 2 * page, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    munmap(two + page, page);
    struct timespec *edge = (struct timespec *)(two + page) - 2;
    edge[0] = (struct timespec){1100000000, 0};
    edge[1] = (struct timespec){1100000001, 0};
    check(utimensat(AT_FDCWD, path, edge, 0) == 0 && stat(path, &s) == 0 && s.st_atim.tv_sec == 1100000000 && s.st_mtim.tv_sec == 1100000001, "a pair at the very end of the memory");
    munmap(two, page);
    unlink(path);
}

int main(int argc, char **argv) {
    // The SEM_UNDO test execs this program again with this argument; it waits
    // a moment so the parent can see the value, then ends with the debt owed
    // (semop(2)).
    if (argc > 1 && !strcmp(argv[1], "end-at-once")) {
        usleep(300000);
        _exit(0);
    }
    setvbuf(stdout, 0, _IOLBF, 0);
    vectors();
    signal_stack();
    open_flags();
    one_way();
    permissions();
    states();
    semaphores();
    sem_waiters();
    sem_undo();
    any_port();
    bind_conflicts();
    bind_servers();
    signal_queue();
    message_queues();
    many_messages();
    robust();
    limits();
    small_calls();
    proc_positions();
    access_times();
#ifdef __x86_64__
    old_calls();
#endif
    core_notes();
    unlink("/tmp/cabi-file");
    if (failures) printf("abi: %d failed\n", failures);
    else printf("abi: all ok\n");
    return failures != 0;
}
