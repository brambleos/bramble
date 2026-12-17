#include <errno.h>
#include <signal.h>
#include <stdio.h>
#include <time.h>
#include <unistd.h>
static volatile int got;
static void on_usr1(int s) { (void)s; got = 1; }
int main(void)
{
    struct sigaction al = { 0 };
    al.sa_handler = on_usr1;
    sigaction(SIGALRM, &al, NULL);
    got = 0;
    unsigned rem = alarm(1);
    printf("alarm(1) returned %u (previous)\n", rem);
    struct timespec ts = { 5, 0 }, r = ts;
    long t0 = time(NULL);
    int rc = nanosleep(&ts, &r);
    long t1 = time(NULL);
    printf("rc %d errno %d got %d slept %lds, remainder %ld.%09ld\n",
           rc, errno, got, t1 - t0, (long)r.tv_sec, r.tv_nsec);
    return 0;
}
