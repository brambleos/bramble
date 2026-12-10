#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

static const char *tag;
static const char *path;
static int stubborn;
static int append;
static int delay;

static void on_term(int sig) {
    char line[200];
    if (delay > 0)
        sleep((unsigned)delay);
    int n = snprintf(line, sizeof line, "%s got SIGTERM as pid %d\n", tag, (int)getpid());
    int fd = open(path, O_WRONLY | O_CREAT | (append ? O_APPEND : O_TRUNC), 0644);
    if (fd >= 0) {
        write(fd, line, (size_t)n);
        fsync(fd);
        close(fd);
    }
    (void)sig;
    if (!stubborn)
        _exit(0);
}

int main(int argc, char **argv) {
    int detach = 0;
    int opt;
    while ((opt = getopt(argc, argv, "diaw:")) != -1) {
        if (opt == 'd')
            detach = 1;
        else if (opt == 'i')
            stubborn = 1;
        else if (opt == 'a')
            append = 1;
        else if (opt == 'w')
            delay = atoi(optarg);
        else
            return 2;
    }
    if (optind + 2 != argc) {
        fprintf(stderr, "usage: termfile [-d] [-i] [-a] [-w SECONDS] TAG FILE\n");
        return 2;
    }
    tag = argv[optind];
    path = argv[optind + 1];
    signal(SIGHUP, SIG_IGN);
    signal(SIGTERM, on_term);
    if (detach) {
        pid_t pid = fork();
        if (pid < 0) {
            perror("termfile: fork");
            return 1;
        }
        if (pid > 0) {
            printf("termfile: %s running as pid %d\n", tag, (int)pid);
            return 0;
        }
        setsid();
        int null = open("/dev/null", O_RDWR);
        if (null >= 0) {
            dup2(null, 0);
            dup2(null, 1);
            dup2(null, 2);
        }
    } else {
        printf("termfile: %s running as pid %d\n", tag, (int)getpid());
        fflush(stdout);
    }
    for (;;)
        sleep(60);
}
