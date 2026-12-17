/* What a command leaves running when it ends.

   cleave.app --orphan F    ends at once; its child, in the same session, writes F later
   cleave.app --double F    forks twice and ends before the grandchild has called setsid
   cleave.app --nohup F     the same as --orphan, with SIGHUP ignored
   cleave.app --check F...  waits for each file, and says how long after its start it was written */
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static void nap(long ms) {
    struct timespec ts = {ms / 1000, ms % 1000 * 1000000};
    while (nanosleep(&ts, &ts) < 0) {}
}

static void leave(const char *path, const char *how) {
    char line[64];
    nap(400);
    int n = snprintf(line, sizeof line, "%s ppid %d\n", how, (int)getppid());
    int fd = open(path, O_WRONLY | O_CREAT | O_TRUNC, 0644);
    if (fd < 0 || write(fd, line, n) != n)
        _exit(1);
    close(fd);
    _exit(0);
}

static int check(char **files) {
    int failed = 0;
    for (; *files; files++) {
        char line[64] = "";
        for (int i = 0; i < 300 && !*line; i++) {
            FILE *f = fopen(*files, "r");
            if (f) {
                if (!fgets(line, sizeof line, f))
                    *line = 0;
                fclose(f);
            }
            if (!*line)
                nap(10);
        }
        line[strcspn(line, "\n")] = 0;
        int adopted = strstr(line, "ppid 1") != NULL && !strstr(line, "ppid 1 ");
        printf("%s %s: %s\n", *line && adopted ? "ok  " : "FAIL", *files, *line ? line : "never written");
        failed += !*line || !adopted;
    }
    printf("leave checks: %d failed\n", failed);
    return failed != 0;
}

int main(int argc, char **argv) {
    if (argc < 3)
        return 2;
    if (!strcmp(argv[1], "--check"))
        return check(argv + 2);
    if (!strcmp(argv[1], "--nohup"))
        signal(SIGHUP, SIG_IGN);
    pid_t child = fork();
    if (child < 0)
        return 1;
    if (strcmp(argv[1], "--double")) {
        if (child == 0)
            leave(argv[2], argv[1]);
        return 0;
    }
    if (child == 0) {
        if (fork() == 0) {
            nap(200);
            if (setsid() < 0)
                _exit(1);
            leave(argv[2], argv[1]);
        }
        _exit(0);
    }
    waitpid(child, NULL, 0);
    return 0;
}
