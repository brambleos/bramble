#include <stdio.h>
#include <stdlib.h>
#include <sys/wait.h>
#include <unistd.h>
#include "stats.h"

int main(int argc, char **argv) {
    long n = argc > 1 ? atol(argv[1]) : 100;
    int p[2];
    if (pipe(p) != 0) return 1;
    pid_t pid = fork();
    if (pid == 0) {
        close(p[0]);
        long total = sum_to(n);
        write(p[1], &total, sizeof total);
        _exit(0);
    }
    close(p[1]);
    long child = 0;
    read(p[0], &child, sizeof child);
    int status = 0;
    waitpid(pid, &status, 0);
    printf("portdemo: %ld from the child, %ld here\n", child, sum_to(n));
    return child == sum_to(n) && WIFEXITED(status) ? 0 : 1;
}
