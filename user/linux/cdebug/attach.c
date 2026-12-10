#include <signal.h>
#include <stdio.h>
#include <sys/wait.h>
#include <unistd.h>

int main(void)
{
    pid_t target = fork();
    if (target == 0) {
        execl("/usr/bin/loop", "loop", (char *)0);
        _exit(127);
    }
    usleep(300000);
    pid_t gdb = fork();
    if (gdb == 0) {
        char pid[16];
        snprintf(pid, sizeof pid, "%d", target);
        execl("/bin/gdb", "gdb", "-batch", "-ex", "bt", "-ex", "print counter > 0", "-ex", "info registers pc", "-ex", "detach",
              "/usr/bin/loop", pid, (char *)0);
        _exit(127);
    }
    int status = 0;
    waitpid(gdb, &status, 0);
    kill(target, SIGKILL);
    int gone = 0;
    waitpid(target, &gone, 0);
    printf("gdb exited with %d, target ended by signal %d\n", WEXITSTATUS(status), WIFSIGNALED(gone) ? WTERMSIG(gone) : 0);
    return 0;
}
