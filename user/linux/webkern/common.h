#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <poll.h>
#include <pthread.h>
#include <sched.h>
#include <semaphore.h>
#include <signal.h>
#include <stdarg.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/types.h>
#include <sys/uio.h>
#include <sys/un.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

extern int failures;
extern const char *area;
extern char self_path[PATH_MAX];

void report(int ok, int err, const char *fmt, ...);
void note(const char *fmt, ...);

#define check(cond, ...)                      \
    do {                                      \
        int ok_ = !!(cond);                   \
        int err_ = errno;                     \
        report(ok_, err_, __VA_ARGS__);       \
        errno = err_;                         \
    } while (0)

long now_us(void);
long now_ms(void);
int cores(void);
int pin(int core);
pid_t tid(void);
int write_all(int fd, const void *data, size_t n);
int read_all(int fd, void *data, size_t n);
ssize_t send_fds(int sock, const int *fds, int n, const void *data, size_t len, int flags);
ssize_t recv_fds(int sock, int *fds, int *n, int max, void *data, size_t len, int flags, int *mflags);
int cloexec(int fd);
int valid_fd(int fd);
uint64_t fnv(const void *data, size_t n, uint64_t h);
long free_kib(void);
long rss_kib(void);
int read_file(const char *path, char *buf, size_t size);
void sleep_ms(long ms);
int child_main(int argc, char **argv);
int child_wx(void);

void test_unix(void);
void test_shm(void);
void test_events(void);
void test_jit(void);
void test_vm(void);
void test_suspend(void);
void test_spawn(void);
void test_misc(void);
int child_unix(int argc, char **argv);
int child_shm(int argc, char **argv);
int child_spawn(int argc, char **argv);
