#include <errno.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ptrace.h>
#include <sys/wait.h>
#include <unistd.h>

static pid_t idle(uid_t uid, int run)
{
    pid_t pid = fork();
    if (pid == 0) {
        if (uid && (setgid(uid) || setuid(uid)))
            _exit(2);
        if (run)
            execl("/usr/bin/loop", "loop", (char *)0);
        for (;;)
            pause();
    }
    return pid;
}

static const char *attach(pid_t pid)
{
    if (ptrace(PTRACE_ATTACH, pid, 0, 0) == 0) {
        int status;
        waitpid(pid, &status, __WALL);
        ptrace(PTRACE_DETACH, pid, 0, 0);
        return "allowed";
    }
    return strerror(errno);
}

int main(int argc, char **argv)
{
    uid_t uid = argc > 1 ? atoi(argv[1]) : 1000;
    pid_t root = idle(0, 0);
    pid_t dropped = idle(uid, 0);
    usleep(100000);
    printf("root attaches to its own child: %s\n", attach(root));
    pid_t pid = fork();
    if (pid == 0) {
        if (setgid(uid) || setuid(uid)) {
            printf("setuid failed: %s\n", strerror(errno));
            _exit(2);
        }
        pid_t mine = idle(0, 1);
        usleep(100000);
        printf("uid %d attaches to a root process: %s\n", getuid(), attach(root));
        printf("uid %d attaches to a process that dropped root: %s\n", getuid(), attach(dropped));
        printf("uid %d attaches to its own process: %s\n", getuid(), attach(mine));
        kill(mine, SIGKILL);
        waitpid(mine, 0, 0);
        _exit(0);
    }
    waitpid(pid, 0, 0);
    kill(root, SIGKILL);
    kill(dropped, SIGKILL);
    waitpid(root, 0, 0);
    waitpid(dropped, 0, 0);
    return 0;
}
