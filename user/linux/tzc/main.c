#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

static int show(time_t t) {
    struct tm tm;
    char buf[96];
    if (!localtime_r(&t, &tm)) {
        printf("tzc %lld localtime failed\n", (long long)t);
        return 1;
    }
    strftime(buf, sizeof buf, "%Y-%m-%d %H:%M:%S %Z %z", &tm);
    struct tm back = tm;
    time_t again = mktime(&back);
    printf("tzc %lld %s dst=%d mktime=%s\n", (long long)t, buf, tm.tm_isdst > 0, again == t ? "same" : "differs");
    return again == t ? 0 : 1;
}

int main(int argc, char **argv) {
    int bad = 0;
    const char *tz = getenv("TZ");
    printf("tzc TZ=%s\n", tz ? tz : "(unset)");
    if (argc < 2)
        return show(time(NULL));
    for (int i = 1; i < argc; i++)
        bad |= show((time_t)strtoll(argv[i], NULL, 10));
    return bad;
}
