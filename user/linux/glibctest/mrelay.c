#include <spawn.h>
#include <stdio.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

extern char **environ;

int main(int argc, char **argv)
{
    if (argc >= 3 && !strcmp(argv[1], "say")) {
        printf("musl relay: %s\n", argv[2]);
        return 0;
    }
    if (argc >= 3 && !strcmp(argv[1], "run")) {
        pid_t pid;
        if (posix_spawn(&pid, argv[2], NULL, NULL, argv + 2, environ) != 0)
            return 126;
        int status = 0;
        waitpid(pid, &status, 0);
        return WIFEXITED(status) ? WEXITSTATUS(status) : 128;
    }
    if (argc >= 3 && !strcmp(argv[1], "exec")) {
        execv(argv[2], argv + 2);
        return 127;
    }
    fprintf(stderr, "usage: mrelay say TEXT | run PROGRAM ARGS | exec PROGRAM ARGS\n");
    return 2;
}
