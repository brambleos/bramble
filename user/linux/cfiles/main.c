#include <stdio.h>
#include <string.h>
#include <dirent.h>
#include <errno.h>
#include <unistd.h>
#include <sys/stat.h>

int main(void) {
    const char *dir = "cfiles-dir";
    const char *file = "cfiles-dir/data.txt";
    const char *renamed = "cfiles-dir/renamed.txt";
    rmdir(dir);
    if (mkdir(dir, 0755) != 0) {
        printf("cfiles: mkdir failed: %s\n", strerror(errno));
        return 1;
    }
    printf("created the folder\n");
    FILE *f = fopen(file, "w");
    if (!f) {
        printf("cfiles: fopen for write failed: %s\n", strerror(errno));
        return 1;
    }
    fprintf(f, "first line\n");
    fclose(f);
    printf("wrote the file\n");
    f = fopen(file, "a");
    if (!f) {
        printf("cfiles: fopen for append failed: %s\n", strerror(errno));
        return 1;
    }
    fprintf(f, "second line\n");
    fclose(f);
    printf("appended to the file\n");
    f = fopen(file, "r");
    if (!f) {
        printf("cfiles: fopen for read failed: %s\n", strerror(errno));
        return 1;
    }
    char line[128];
    int lines = 0;
    while (fgets(line, sizeof line, f)) {
        line[strcspn(line, "\r\n")] = 0;
        printf("line %d: %s\n", lines + 1, line);
        lines++;
    }
    fclose(f);
    printf("read %d lines\n", lines);
    DIR *d = opendir(dir);
    if (!d) {
        printf("cfiles: opendir failed: %s\n", strerror(errno));
        return 1;
    }
    int entries = 0;
    struct dirent *e;
    while ((e = readdir(d))) {
        printf("entry %s\n", e->d_name);
        entries++;
    }
    closedir(d);
    printf("listed %d entries\n", entries);
    if (rename(file, renamed) != 0) {
        printf("cfiles: rename failed: %s\n", strerror(errno));
        return 1;
    }
    printf("renamed the file\n");
    struct stat st;
    if (stat(renamed, &st) != 0) {
        printf("cfiles: stat failed: %s\n", strerror(errno));
        return 1;
    }
    printf("metadata length %lld\n", (long long)st.st_size);
    if (unlink(renamed) != 0) {
        printf("cfiles: unlink failed: %s\n", strerror(errno));
        return 1;
    }
    if (rmdir(dir) != 0) {
        printf("cfiles: rmdir failed: %s\n", strerror(errno));
        return 1;
    }
    printf("removed everything\n");
    f = fopen("cfiles-missing.txt", "r");
    if (f) {
        printf("cfiles: opening a missing file succeeded\n");
        return 1;
    }
    if (errno == ENOENT) {
        printf("missing file gives ENOENT\n");
    } else {
        printf("cfiles: missing file gave %s\n", strerror(errno));
        return 1;
    }
    return 8;
}
