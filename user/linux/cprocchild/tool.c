/*
 * tool.c — a program with no window, for the process tests to run through execve and posix_spawn.
 *
 * The tests need something a child process can exec that prints a line and leaves. /bin/ls in
 * this image is a zero-byte stub the kernel answers from the package table, and procchild.app
 * itself is refused as an exec target because it wants a window, so the tests carry their own
 * tool. It always leaves 0 — reading the directory is a favour, not a result, and an app kept to
 * its own folder cannot read /root — and prints names so the reader can see it really ran.
 */
#include <dirent.h>
#include <errno.h>
#include <stdio.h>

int main(int argc, char **argv)
{
    const char *what = argc > 1 ? argv[1] : "/tmp";
    DIR *d;
    struct dirent *e;
    int n = 0;
    printf("procchild-tool ran with `%s`\n", what);
    d = opendir(what);
    if (d) {
        while ((e = readdir(d)) && n < 4)
            if (e->d_name[0] != '.')
                printf("%s\n", e->d_name), n++;
        closedir(d);
    } else {
        printf("(no listing, errno %d)\n", d ? 0 : errno ? errno : 20);
    }
    fflush(stdout);
    return 0;
}
