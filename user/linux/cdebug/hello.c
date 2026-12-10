#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

int main(int argc, char **argv)
{
    if (argc > 1 && strcmp(argv[1], "fork") == 0) {
        pid_t pid = fork();
        if (pid == 0) {
            execl("/usr/bin/prog", "prog", "3", (char *)0);
            _exit(127);
        }
        int status = 0;
        waitpid(pid, &status, 0);
        printf("child %d ended with %d\n", pid, WEXITSTATUS(status));
        return 0;
    }
    int fd = open("/root/traced.txt", O_WRONLY | O_CREAT | O_TRUNC, 0644);
    if (fd >= 0) {
        write(fd, "traced\n", 7);
        close(fd);
    }
    printf("hello from a traced program\n");
    return 0;
}
