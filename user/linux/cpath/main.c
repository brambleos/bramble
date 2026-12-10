#include <errno.h>
#include <spawn.h>
#include <stdio.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

extern char **environ;

int main(int argc, char **argv) {
    const char *self = strrchr(argv[0], '/') ? strrchr(argv[0], '/') + 1 : argv[0];
    if (argc < 3) {
        printf("%.*s ready\n", (int)strcspn(self, "."), self);
        return 0;
    }
    if (!strcmp(argv[1], "spawn")) {
        pid_t pid;
        int r = posix_spawnp(&pid, argv[2], NULL, NULL, argv + 2, environ);
        if (r) {
            printf("cpath: posix_spawnp %s: %s\n", argv[2], strerror(r));
            return 1;
        }
        int st = 0;
        waitpid(pid, &st, 0);
        printf("cpath: spawned %s, status %d\n", argv[2], WEXITSTATUS(st));
        return WEXITSTATUS(st);
    }
    execvp(argv[2], argv + 2);
    printf("cpath: execvp %s: %s\n", argv[2], strerror(errno));
    return 127;
}
