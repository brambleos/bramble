/* ctimerfd: a thread that waits on a timerfd wakes when the timer runs out, or is set anew by another
 * thread, and at no other time.
 *
 * Async runtimes keep a timerfd in the epoll set their one thread sleeps in. The kernel used to run
 * such a wait again, on core 0, for every change of anything in the system that names no object.
 * Setting an unrelated timer is such a change: the last mode makes thousands while a wait sleeps
 * and counts in /proc/bramble/speed how often the kernel looked at an epoll set meanwhile.
 */
#include <errno.h>
#include <poll.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/eventfd.h>
#include <sys/timerfd.h>
#include <time.h>
#include <unistd.h>

static int failures;

static double now_ms(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec * 1e3 + t.tv_nsec / 1e6;
}

static void set(int fd, long first_ms, long every_ms) {
    struct itimerspec t = {{every_ms / 1000, every_ms % 1000 * 1000000}, {first_ms / 1000, first_ms % 1000 * 1000000}};
    if (timerfd_settime(fd, 0, &t, NULL) != 0) {
        printf("ctimerfd: settime: %s\n", strerror(errno));
        failures++;
    }
}

static void check(const char *name, int good, double took) {
    printf("ctimerfd: %s %s (%.1f ms)\n", name, good ? "ok" : "FAILED", took);
    failures += !good;
}

struct late {
    int fd;
    long after_ms, first_ms;
};

static void *set_later(void *p) {
    struct late *l = p;
    usleep(l->after_ms * 1000);
    set(l->fd, l->first_ms, 0);
    return NULL;
}

/* how: 0 epoll_wait, 1 poll, 2 read */
static double wait_for(int fd, int how, int *got) {
    double t = now_ms();
    uint64_t n = 0;
    if (how == 0) {
        int ep = epoll_create1(0), other = eventfd(0, 0);
        struct epoll_event e = {EPOLLIN, {.fd = fd}}, o = {EPOLLIN, {.fd = other}}, out;
        epoll_ctl(ep, EPOLL_CTL_ADD, fd, &e);
        epoll_ctl(ep, EPOLL_CTL_ADD, other, &o);
        *got = epoll_wait(ep, &out, 1, 3000) == 1 && out.data.fd == fd;
        close(other);
        close(ep);
    } else if (how == 1) {
        struct pollfd p = {fd, POLLIN, 0};
        *got = poll(&p, 1, 3000) == 1 && p.revents == POLLIN;
    } else {
        *got = 1;
    }
    *got = *got && read(fd, &n, 8) == 8 && n == 1;
    return now_ms() - t;
}

static long scans(void) {
    static char text[1 << 20];
    FILE *f = fopen("/proc/bramble/speed", "r");
    if (!f) return -1;
    text[fread(text, 1, sizeof text - 1, f)] = 0;
    fclose(f);
    char *at = strstr(text, "epoll scans ");
    return at ? atol(at + 12) : -1;
}

static volatile int waited;

/* Lives until the wait is over: a program with one thread left waits inside its call. */
static void *many(void *p) {
    int fd = timerfd_create(CLOCK_MONOTONIC, 0);
    (void)p;
    for (int i = 0; i < 4000; i++) {
        set(fd, 60000, 0);
        if (i % 40 == 0) usleep(1000);
    }
    while (!waited) usleep(20000);
    close(fd);
    return NULL;
}

int main(void) {
    static const char *names[] = {"epoll", "poll", "read"};
    char name[64];
    int got;
    for (int how = 0; how < 3; how++) {
        int fd = timerfd_create(CLOCK_MONOTONIC, TFD_CLOEXEC);
        set(fd, 50, 0);
        double took = wait_for(fd, how, &got);
        snprintf(name, sizeof name, "%s wakes when the timer runs out", names[how]);
        check(name, got && took >= 45 && took < 250, took);

        struct late l = {fd, 40, 40};
        pthread_t t;
        pthread_create(&t, NULL, set_later, &l);
        took = wait_for(fd, how, &got);
        pthread_join(t, NULL);
        snprintf(name, sizeof name, "%s sees a timer set by another thread", names[how]);
        check(name, got && took >= 75 && took < 300, took);

        set(fd, 60000, 0);
        l = (struct late){fd, 40, 20};
        pthread_create(&t, NULL, set_later, &l);
        took = wait_for(fd, how, &got);
        pthread_join(t, NULL);
        snprintf(name, sizeof name, "%s sees a timer moved nearer", names[how]);
        check(name, got && took >= 55 && took < 300, took);
        close(fd);
    }

    int fd = timerfd_create(CLOCK_MONOTONIC, 0), ep = epoll_create1(0);
    struct epoll_event e = {EPOLLIN, {.fd = fd}}, out;
    epoll_ctl(ep, EPOLL_CTL_ADD, fd, &e);
    set(fd, 20, 20);
    uint64_t sum = 0, n;
    double t = now_ms();
    while (sum < 10 && epoll_wait(ep, &out, 1, 1000) == 1 && read(fd, &n, 8) == 8) sum += n;
    t = now_ms() - t;
    check("a repeating timer runs out ten times", sum >= 10 && t >= 190 && t < 500, t);

    set(fd, 1500, 0);
    long before = scans();
    pthread_t other;
    pthread_create(&other, NULL, many, NULL);
    t = now_ms();
    int ready = epoll_wait(ep, &out, 1, 5000);
    t = now_ms() - t;
    long looked = scans() - before;
    waited = 1;
    pthread_join(other, NULL);
    printf("ctimerfd: %ld epoll scans while 4000 other timers were set\n", looked);
    check("a sleeping wait is left alone", ready == 1 && before >= 0 && looked < 400, t);

    printf(failures ? "ctimerfd: FAILED (%d)\n" : "ctimerfd: all ok\n", failures);
    return failures != 0;
}
