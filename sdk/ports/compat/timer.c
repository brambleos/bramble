#include <errno.h>
#include <pthread.h>
#include <signal.h>
#include <stdlib.h>
#include <time.h>

struct bramble_timer {
    pthread_mutex_t lock;
    pthread_cond_t cond;
    struct timespec due;
    int armed;
    int gone;
    void (*fn)(union sigval);
    union sigval val;
};

static void *bramble_timer_run(void *arg)
{
    struct bramble_timer *t = arg;
    pthread_mutex_lock(&t->lock);
    while (!t->gone) {
        if (!t->armed) {
            pthread_cond_wait(&t->cond, &t->lock);
            continue;
        }
        if (pthread_cond_timedwait(&t->cond, &t->lock, &t->due) == ETIMEDOUT && t->armed && !t->gone) {
            t->armed = 0;
            pthread_mutex_unlock(&t->lock);
            t->fn(t->val);
            pthread_mutex_lock(&t->lock);
        }
    }
    pthread_mutex_unlock(&t->lock);
    pthread_cond_destroy(&t->cond);
    pthread_mutex_destroy(&t->lock);
    free(t);
    return 0;
}

int timer_create(clockid_t clock, struct sigevent *restrict ev, timer_t *restrict id)
{
    struct bramble_timer *t;
    pthread_condattr_t attr;
    pthread_t thread;
    if (!ev || ev->sigev_notify != SIGEV_THREAD || !ev->sigev_notify_function || clock != CLOCK_MONOTONIC) {
        errno = EINVAL;
        return -1;
    }
    t = calloc(1, sizeof *t);
    if (!t) {
        errno = EAGAIN;
        return -1;
    }
    pthread_mutex_init(&t->lock, 0);
    pthread_condattr_init(&attr);
    pthread_condattr_setclock(&attr, CLOCK_MONOTONIC);
    pthread_cond_init(&t->cond, &attr);
    pthread_condattr_destroy(&attr);
    t->fn = ev->sigev_notify_function;
    t->val = ev->sigev_value;
    if (pthread_create(&thread, 0, bramble_timer_run, t)) {
        pthread_cond_destroy(&t->cond);
        pthread_mutex_destroy(&t->lock);
        free(t);
        errno = EAGAIN;
        return -1;
    }
    pthread_detach(thread);
    *id = (timer_t)t;
    return 0;
}

int timer_settime(timer_t id, int flags, const struct itimerspec *restrict value, struct itimerspec *restrict old)
{
    struct bramble_timer *t = (struct bramble_timer *)id;
    struct timespec now;
    if (old) {
        old->it_interval.tv_sec = old->it_interval.tv_nsec = 0;
        old->it_value.tv_sec = old->it_value.tv_nsec = 0;
    }
    pthread_mutex_lock(&t->lock);
    if (value->it_value.tv_sec == 0 && value->it_value.tv_nsec == 0) {
        t->armed = 0;
    } else if (flags & TIMER_ABSTIME) {
        t->due = value->it_value;
        t->armed = 1;
    } else {
        clock_gettime(CLOCK_MONOTONIC, &now);
        t->due.tv_sec = now.tv_sec + value->it_value.tv_sec;
        t->due.tv_nsec = now.tv_nsec + value->it_value.tv_nsec;
        if (t->due.tv_nsec >= 1000000000) {
            t->due.tv_sec++;
            t->due.tv_nsec -= 1000000000;
        }
        t->armed = 1;
    }
    pthread_cond_signal(&t->cond);
    pthread_mutex_unlock(&t->lock);
    return 0;
}

int timer_delete(timer_t id)
{
    struct bramble_timer *t = (struct bramble_timer *)id;
    pthread_mutex_lock(&t->lock);
    t->gone = 1;
    pthread_cond_signal(&t->cond);
    pthread_mutex_unlock(&t->lock);
    return 0;
}
